//! eSCL against a fake device: a tiny HTTP server answering like a real scanner.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:Version>2.63</pwg:Version>
  <pwg:MakeAndModel>Acme ScanJet 3000</pwg:MakeAndModel>
  <scan:UUID>urn:uuid:4509A320-00A0-008F-00B6-002507510EEB</scan:UUID>
  <scan:Platen>
    <scan:PlatenInputCaps>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MaxHeight>3508</scan:MaxHeight>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode><scan:ColorMode>RGB48</scan:ColorMode><scan:ColorMode>Grayscale8</scan:ColorMode></scan:ColorModes>
          <scan:DocumentFormats><pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat><pwg:DocumentFormat>image/png</pwg:DocumentFormat><scan:DocumentFormatExt>application/pdf</scan:DocumentFormatExt></scan:DocumentFormats>
          <scan:SupportedResolutions>
            <scan:DiscreteResolutions>
              <scan:DiscreteResolution><scan:XResolution>300</scan:XResolution><scan:YResolution>300</scan:YResolution></scan:DiscreteResolution>
              <scan:DiscreteResolution><scan:XResolution>75</scan:XResolution><scan:YResolution>75</scan:YResolution></scan:DiscreteResolution>
            </scan:DiscreteResolutions>
          </scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:PlatenInputCaps>
  </scan:Platen>
  <scan:Adf>
    <scan:AdfSimplexInputCaps>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MaxHeight>4200</scan:MaxHeight>
      <scan:SettingProfiles><scan:SettingProfile>
        <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode></scan:ColorModes>
        <scan:DocumentFormats><pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat></scan:DocumentFormats>
        <scan:SupportedResolutions><scan:XResolutionRange><scan:Min>100</scan:Min><scan:Max>600</scan:Max><scan:Step>100</scan:Step></scan:XResolutionRange></scan:SupportedResolutions>
      </scan:SettingProfile></scan:SettingProfiles>
    </scan:AdfSimplexInputCaps>
  </scan:Adf>
</scan:ScannerCapabilities>"#;

/// A 4×3 16-bit RGB PNG whose first pixel is (1000, 2000, 3000).
fn page_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 4, 3);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Sixteen);
    let mut w = enc.write_header().unwrap();
    let mut data = vec![0u8; 4 * 3 * 6];
    for (i, v) in [1000u16, 2000, 3000].iter().enumerate() {
        data[i * 2..i * 2 + 2].copy_from_slice(&v.to_be_bytes());
    }
    w.write_image_data(&data).unwrap();
    drop(w);
    out
}

struct Fake {
    base: String,
    posted: Arc<Mutex<Vec<String>>>,
}

/// Serves capabilities, accepts one job, delivers `busy_polls` 503s then one page, then 404.
fn fake(busy_polls: usize) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/eSCL", listener.local_addr().unwrap());
    let posted = Arc::new(Mutex::new(Vec::new()));
    let log = posted.clone();
    std::thread::spawn(move || {
        let (mut busy, mut served) = (busy_polls, false);
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let mut parts = line.split_whitespace();
            let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let (status, headers, payload): (&str, String, Vec<u8>) = match (method, path) {
                ("GET", "/eSCL/ScannerCapabilities") => ("200 OK", "Content-Type: text/xml\r\n".into(), CAPS.as_bytes().to_vec()),
                ("POST", "/eSCL/ScanJobs") => {
                    log.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                    ("201 Created", "Location: /eSCL/ScanJobs/42\r\n".into(), Vec::new())
                }
                ("GET", "/eSCL/ScanJobs/42/NextDocument") if busy > 0 => {
                    busy -= 1;
                    ("503 Service Unavailable", String::new(), Vec::new())
                }
                ("GET", "/eSCL/ScanJobs/42/NextDocument") if !served => {
                    served = true;
                    ("200 OK", "Content-Type: image/png\r\n".into(), page_png())
                }
                _ => ("404 Not Found", String::new(), Vec::new()),
            };
            let head = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&payload);
        }
    });
    Fake { base, posted }
}

#[test]
fn parses_capabilities() {
    let c = parse_caps(CAPS).unwrap();
    assert_eq!(c.make_and_model, "Acme ScanJet 3000");
    let platen = &c.sources[0].caps;
    assert_eq!(platen.source, Source::Flatbed);
    assert_eq!(platen.resolutions, [75, 300]);
    assert_eq!(platen.color_modes, [ColorMode::Color, ColorMode::Gray]);
    assert_eq!(platen.bit_depths, [8, 16]);
    assert!((platen.max_area_mm.0 - 215.9).abs() < 0.1);
    let adf = &c.sources[1].caps;
    assert_eq!((adf.source, adf.resolutions.clone()), (Source::Adf, vec![100, 200, 300, 400, 600]));
}

#[test]
fn discovers_and_scans_a_16_bit_page() {
    let f = fake(2);
    let b = EsclBackend::with_manual(vec![f.base.clone()], false);
    let found = b.discover(Duration::from_millis(10));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].identity, "uuid:4509a320-00a0-008f-00b6-002507510eeb");
    assert_eq!(found[0].model, "Acme ScanJet 3000");
    let mut s = b.open(&found[0].route).unwrap();
    assert_eq!(s.capabilities().unwrap().sources.len(), 2);
    let req = ScanRequest { source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color, bit_depth: 16, area_mm: Some([0.0, 0.0, 100.0, 50.0]) };
    let mut events = Vec::new();
    let pages = s.scan(&req, &AtomicBool::new(false), &mut |p| events.push(p)).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].size(), (4, 3));
    assert_eq!(&pages[0].to_rgba16().unwrap().data[..4], &[1000, 2000, 3000, 65535]);
    assert_eq!(events, [Progress::Started, Progress::Page(1)]);
    let posted = f.posted.lock().unwrap();
    assert!(posted[0].contains("<scan:ColorMode>RGB48</scan:ColorMode>"), "{}", posted[0]);
    assert!(posted[0].contains("<pwg:Width>1181</pwg:Width>") && posted[0].contains("image/png"), "{}", posted[0]);
}

#[test]
fn refuses_modes_the_device_lacks() {
    let c = parse_caps(CAPS).unwrap();
    let req = ScanRequest { source: Source::Adf, resolution: 300, color_mode: ColorMode::Gray, bit_depth: 8, area_mm: None };
    assert_eq!(scan_settings(&req, &c.sources[1]).err().unwrap().kind, ErrorKind::Rejected);
}

#[test]
fn unreachable_device_is_retryable() {
    let b = EsclBackend::with_manual(vec![], false);
    let mut s = b.open(&Route { transport: Transport::EsclNetwork, address: "http://127.0.0.1:1/eSCL".into() }).unwrap();
    let e = s.capabilities().err().unwrap();
    assert!(e.retry_elsewhere(), "{e}");
}

#[test]
fn reads_the_feeder_state_from_scanner_status() {
    let doc = |st: &str| format!("<scan:ScannerStatus><pwg:State>Idle</pwg:State><scan:AdfState>{st}</scan:AdfState></scan:ScannerStatus>");
    assert_eq!(adf_loaded(&doc("ScannerAdfLoaded")), Some(true));
    assert_eq!(adf_loaded(&doc("ScannerAdfEmpty")), Some(false));
    assert_eq!(adf_loaded(&doc("ScannerAdfJam")), None);
    assert_eq!(adf_loaded("<scan:ScannerStatus><pwg:State>Idle</pwg:State></scan:ScannerStatus>"), None);
}

#[test]
fn rgb24_plus_grayscale16_does_not_imply_rgb48() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:MakeAndModel>Mixed Depth Scanner</pwg:MakeAndModel>
  <scan:Platen>
    <scan:PlatenInputCaps>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MaxHeight>3508</scan:MaxHeight>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode><scan:ColorMode>Grayscale16</scan:ColorMode></scan:ColorModes>
          <scan:DocumentFormats><pwg:DocumentFormat>image/png</pwg:DocumentFormat></scan:DocumentFormats>
          <scan:SupportedResolutions><scan:DiscreteResolutions>
            <scan:DiscreteResolution><scan:XResolution>300</scan:XResolution><scan:YResolution>300</scan:YResolution></scan:DiscreteResolution>
            <scan:DiscreteResolution><scan:XResolution>600</scan:XResolution><scan:YResolution>600</scan:YResolution></scan:DiscreteResolution>
          </scan:DiscreteResolutions></scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:PlatenInputCaps>
  </scan:Platen>
</scan:ScannerCapabilities>"#;
    let parsed = parse_caps(xml).unwrap();
    let platen = &parsed.sources[0];
    assert_eq!(platen.caps.bit_depths_for(ColorMode::Color), vec![8]);
    assert_eq!(platen.caps.bit_depths_for(ColorMode::Gray), vec![16]);
    let rgb48 = ScanRequest { source: Source::Flatbed, resolution: 300, color_mode: ColorMode::Color, bit_depth: 16, area_mm: None };
    assert!(!platen.caps.allows(&rgb48), "RGB24 + Grayscale16 must not allow RGB48");
    assert_eq!(scan_settings(&rgb48, platen).err().unwrap().kind, ErrorKind::Rejected);
    let gray16 = ScanRequest { source: Source::Flatbed, resolution: 600, color_mode: ColorMode::Gray, bit_depth: 16, area_mm: None };
    assert!(platen.caps.allows(&gray16));
}

#[test]
fn normalizes_manual_scanner_addresses() {
    assert_eq!(
        normalize_manual_candidates("192.168.1.50"),
        vec!["https://192.168.1.50/eSCL", "http://192.168.1.50:8080/eSCL", "http://192.168.1.50/eSCL"]
    );
    assert_eq!(
        normalize_manual_candidates("192.168.1.50:8443"),
        vec!["https://192.168.1.50:8443/eSCL", "http://192.168.1.50:8443/eSCL"]
    );
    assert_eq!(
        normalize_manual_candidates("https://scanner.local/eSCL/"),
        vec!["https://scanner.local/eSCL"]
    );
    assert_eq!(
        normalize_manual_candidates("http://10.0.0.5:8080"),
        vec!["http://10.0.0.5:8080/eSCL", "http://10.0.0.5:8080"]
    );
}

#[test]
fn dynamic_manual_urls_and_diagnostics_report() {
    let f = fake(0);
    let b = EsclBackend::with_manual(vec![], false);
    b.add_manual(f.base.clone());
    assert_eq!(b.manual_urls(), vec![f.base.clone()]);
    let reg = crate::Registry::new(vec![Arc::new(b)]);
    let devs = reg.discover(Duration::from_millis(10));
    assert_eq!(devs.len(), 1);
    let _ = reg.capabilities(&devs[0]).unwrap();
    let report = reg.diagnostics_report("0.1.0", &devs);
    assert!(report.contains("ShinScan 0.1.0 Scanner Diagnostics"), "{report}");
    assert!(report.contains("Acme ScanJet 3000"), "{report}");
    assert!(report.contains("eSCL (network)"), "{report}");
}

#[test]
fn escl_usb_ranks_above_escl_network_for_same_device() {
    let f = fake(0);
    let usb_found = probe_escl_found(&f.base, None, String::new(), Transport::EsclUsb, true).unwrap();
    let net_found = probe_escl_found(&f.base, None, String::new(), Transport::EsclNetwork, true).unwrap();
    assert_eq!(usb_found.identity, net_found.identity);
    assert!(Transport::EsclUsb < Transport::EsclNetwork);
}
