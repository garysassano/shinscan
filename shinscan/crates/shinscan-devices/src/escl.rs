//! eSCL (AirScan / Mopria) over the network: discovery by mDNS (`_uscan._tcp`) or a typed-in
//! address, capabilities from `ScannerCapabilities`, scans through `ScanJobs`.
//! Plain HTTP for now; `_uscans` (HTTPS) and IPP-over-USB come later.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use shinscan_image::NativeImage;

use crate::decode::decode_native;

use crate::{Backend, Capabilities, CaptureProfile, ColorMode, Error, ErrorKind, Found, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceFacts, Transport};

const SERVICE: &str = "_uscan._tcp.local.";
/// eSCL measures lengths in 1/300 inch.
const UNITS_PER_MM: f32 = 300.0 / 25.4;

pub struct EsclBackend {
    /// Base URLs typed in by the user (`http://host:port/eSCL`), probed directly.
    pub manual: Vec<String>,
    /// Browse the local network with mDNS.
    pub mdns: bool,
}

impl Default for EsclBackend {
    fn default() -> Self {
        EsclBackend { manual: Vec::new(), mdns: true }
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).timeout(timeout).redirects(0).build()
}

fn http_err(e: ureq::Error, what: &str) -> Error {
    match e {
        ureq::Error::Status(code, r) => {
            let kind = match code {
                503 | 409 => ErrorKind::Busy,
                400 | 415 | 422 => ErrorKind::Rejected,
                _ => ErrorKind::Protocol,
            };
            let body = r.into_string().unwrap_or_default();
            Error::new(kind, format!("{what}: HTTP {code} {}", body.trim().chars().take(200).collect::<String>()))
        }
        ureq::Error::Transport(t) => Error::new(ErrorKind::Unreachable, format!("{what}: {t}")),
    }
}

/// The feeder's state from a `ScannerStatus` document (`None` when it doesn't say).
pub fn adf_loaded(status_xml: &str) -> Option<bool> {
    match status_xml.split("AdfState>").nth(1)?.split('<').next()?.trim() {
        "ScannerAdfLoaded" => Some(true),
        "ScannerAdfEmpty" => Some(false),
        _ => None,
    }
}

fn fetch_caps(base: &str) -> Result<EsclCaps, Error> {
    let url = format!("{base}/ScannerCapabilities");
    let xml = agent(Duration::from_secs(10)).get(&url).call().map_err(|e| http_err(e, "capabilities"))?.into_string().map_err(|e| Error::new(ErrorKind::Protocol, e.to_string()))?;
    parse_caps(&xml)
}

impl Backend for EsclBackend {
    fn transport(&self) -> Transport {
        Transport::EsclNetwork
    }

    fn discover(&self, timeout: Duration) -> Vec<Found> {
        let mut bases: Vec<(String, Option<String>, String)> = Vec::new(); // (base, uuid, name)
        if self.mdns {
            bases.extend(browse(timeout));
        }
        for m in &self.manual {
            bases.push((m.trim_end_matches('/').to_owned(), None, String::new()));
        }
        bases
            .into_iter()
            .map(|(base, uuid, name)| {
                // The capabilities document names the device better than mDNS TXT records do.
                let caps = fetch_caps(&base).ok();
                let uuid = uuid.or_else(|| caps.as_ref().and_then(|c| c.uuid.clone()));
                let model = caps.as_ref().map(|c| c.make_and_model.clone()).filter(|m| !m.is_empty()).unwrap_or(name);
                Found {
                    identity: uuid.map(|u| format!("uuid:{}", normalise_uuid(&u))).unwrap_or_else(|| base.clone()),
                    make: String::new(),
                    model: if model.is_empty() { base.clone() } else { model },
                    route: Route { transport: Transport::EsclNetwork, address: base },
                }
            })
            .collect()
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        Ok(Box::new(Escl { base: route.address.clone(), caps: None }))
    }
}

fn normalise_uuid(u: &str) -> String {
    u.trim().trim_start_matches("urn:").trim_start_matches("uuid:").to_lowercase()
}

/// mDNS browse for `_uscan._tcp`: (base URL, uuid, name).
fn browse(timeout: Duration) -> Vec<(String, Option<String>, String)> {
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return Vec::new() };
    let Ok(rx) = daemon.browse(SERVICE) else { return Vec::new() };
    let end = Instant::now() + timeout;
    let mut out = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => {
                let addrs: Vec<std::net::IpAddr> = info.get_addresses().iter().copied().collect();
                let Some(ip) = addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()) else { continue };
                let host = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
                let rs = info.get_property_val_str("rs").unwrap_or("eSCL").trim_matches('/').to_owned();
                let base = if rs.is_empty() { format!("http://{host}:{}", info.get_port()) } else { format!("http://{host}:{}/{rs}", info.get_port()) };
                let uuid = info.get_property_val_str("uuid").map(str::to_owned);
                let name = info.get_property_val_str("ty").map(str::to_owned).unwrap_or_else(|| info.get_fullname().split('.').next().unwrap_or_default().to_owned());
                if !out.iter().any(|(b, _, _): &(String, _, _)| *b == base) {
                    out.push((base, uuid, name));
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    out
}

// ---------------------------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct EsclSource {
    pub caps: SourceCaps,
    /// eSCL colour mode names the source accepts (`RGB24`, `RGB48`, `Grayscale8`…).
    pub modes: Vec<String>,
    pub formats: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EsclCaps {
    pub make_and_model: String,
    pub uuid: Option<String>,
    pub sources: Vec<EsclSource>,
}

const STANDARD_DPI: [u32; 10] = [75, 100, 150, 200, 300, 400, 600, 1200, 2400, 4800];

fn child<'a>(n: roxmltree::Node<'a, 'a>, name: &str) -> Option<roxmltree::Node<'a, 'a>> {
    n.children().find(|c| c.tag_name().name() == name)
}
fn text_of(n: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    n.descendants().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).map(|t| t.trim().to_owned())
}
fn num(n: roxmltree::Node<'_, '_>, name: &str) -> Option<u32> {
    text_of(n, name).and_then(|t| t.parse().ok())
}

pub fn parse_caps(xml: &str) -> Result<EsclCaps, Error> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| Error::new(ErrorKind::Protocol, format!("capabilities XML: {e}")))?;
    let root = doc.root_element();
    let mut sources = Vec::new();
    let inputs = [("Platen", "PlatenInputCaps", Source::Flatbed), ("Adf", "AdfSimplexInputCaps", Source::Adf), ("Adf", "AdfDuplexInputCaps", Source::AdfDuplex)];
    let parse_mode = |m: &str| -> Option<(ColorMode, u8)> {
        match m {
            "RGB24" => Some((ColorMode::Color, 8)),
            "RGB48" => Some((ColorMode::Color, 16)),
            "Grayscale8" => Some((ColorMode::Gray, 8)),
            "Grayscale16" => Some((ColorMode::Gray, 16)),
            "BlackAndWhite1" => Some((ColorMode::BlackWhite, 1)),
            _ => None,
        }
    };
    let extract_res = |node: roxmltree::Node<'_, '_>| -> Vec<u32> {
        let mut r = Vec::new();
        for d in node.descendants() {
            match d.tag_name().name() {
                "DiscreteResolution" => r.extend(num(d, "XResolution")),
                "XResolutionRange" => {
                    if let (Some(min), Some(max)) = (num(d, "Min"), num(d, "Max")) {
                        let step = num(d, "Step").unwrap_or(1).max(1);
                        r.extend(STANDARD_DPI.iter().copied().filter(|&v| v >= min && v <= max && (v - min) % step == 0));
                    }
                }
                _ => {}
            }
        }
        r.sort();
        r.dedup();
        r
    };
    for (holder, caps_name, source) in inputs {
        let Some(input) = child(root, holder).and_then(|h| child(h, caps_name)) else { continue };
        let (mut modes, mut formats, mut res) = (Vec::<String>::new(), Vec::<String>::new(), Vec::<u32>::new());
        let mut profiles = Vec::<CaptureProfile>::new();

        for sp in input.descendants().filter(|d| d.tag_name().name() == "SettingProfile") {
            let mut sp_modes = Vec::new();
            for d in sp.descendants() {
                match d.tag_name().name() {
                    "ColorMode" => {
                        if let Some(t) = d.text().map(|t| t.trim().to_owned()) {
                            if let Some(pair) = parse_mode(&t) {
                                if !sp_modes.contains(&pair) {
                                    sp_modes.push(pair);
                                }
                            }
                            modes.push(t);
                        }
                    }
                    "DocumentFormat" | "DocumentFormatExt" => formats.extend(d.text().map(|t| t.trim().to_owned())),
                    _ => {}
                }
            }
            let sp_res = extract_res(sp);
            res.extend(sp_res.iter().copied());
            if !sp_modes.is_empty() && !sp_res.is_empty() {
                profiles.push(CaptureProfile { resolutions: sp_res, mode_depths: sp_modes });
            }
        }
        // Fallback for non-standard XML without <SettingProfile> wrappers.
        if profiles.is_empty() {
            for d in input.descendants() {
                match d.tag_name().name() {
                    "ColorMode" => modes.extend(d.text().map(|t| t.trim().to_owned())),
                    "DocumentFormat" | "DocumentFormatExt" => formats.extend(d.text().map(|t| t.trim().to_owned())),
                    _ => {}
                }
            }
            res = extract_res(input);
            let mut mode_depths = Vec::new();
            for m in &modes {
                if let Some(pair) = parse_mode(m) {
                    if !mode_depths.contains(&pair) {
                        mode_depths.push(pair);
                    }
                }
            }
            if !mode_depths.is_empty() && !res.is_empty() {
                profiles.push(CaptureProfile { resolutions: res.clone(), mode_depths });
            }
        }

        modes.sort();
        modes.dedup();
        formats.sort();
        formats.dedup();
        res.sort();
        res.dedup();
        let mut color_modes = Vec::new();
        let mut bits = Vec::new();
        for p in &profiles {
            for &(cm, b) in &p.mode_depths {
                if !color_modes.contains(&cm) {
                    color_modes.push(cm);
                }
                if b > 1 && !bits.contains(&b) {
                    bits.push(b);
                }
            }
        }
        bits.sort();
        let w = num(input, "MaxWidth").unwrap_or(2550) as f32 / UNITS_PER_MM;
        let h = num(input, "MaxHeight").unwrap_or(3508) as f32 / UNITS_PER_MM;
        sources.push(EsclSource {
            caps: SourceCaps { source, resolutions: res, color_modes, bit_depths: bits, max_area_mm: (w, h), infrared: false, profiles },
            modes,
            formats,
        });
    }
    if sources.is_empty() {
        return Err(Error::new(ErrorKind::Protocol, "capabilities list no input source"));
    }
    Ok(EsclCaps { make_and_model: text_of(root, "MakeAndModel").unwrap_or_default(), uuid: text_of(root, "UUID"), sources })
}

/// The `ScanSettings` document for a request, plus the negotiated MIME format.
pub fn scan_settings_with_format(req: &ScanRequest, src: &EsclSource) -> Result<(String, &'static str), Error> {
    if !src.caps.allows(req) {
        return Err(Error::new(
            ErrorKind::Rejected,
            format!("{} {} dpi {}-bit not offered together by this source", req.color_mode.label(), req.resolution, req.bit_depth),
        ));
    }
    let mode = match (req.color_mode, req.bit_depth) {
        (ColorMode::Color, 16) => "RGB48",
        (ColorMode::Color, _) => "RGB24",
        (ColorMode::Gray, 16) => "Grayscale16",
        (ColorMode::Gray, _) => "Grayscale8",
        (ColorMode::BlackWhite, _) => "BlackAndWhite1",
    };
    if !src.modes.iter().any(|m| m == mode) {
        return Err(Error::new(ErrorKind::Rejected, format!("{mode} not offered by the device")));
    }
    let format = ["image/png", "image/jpeg"].into_iter().find(|f| src.formats.iter().any(|x| x == f)).ok_or_else(|| Error::new(ErrorKind::Rejected, "device offers no PNG or JPEG output"))?;
    let (max_w, max_h) = src.caps.max_area_mm;
    let [x, y, w, h] = req.area_mm.unwrap_or([0.0, 0.0, max_w, max_h]);
    let u = |mm: f32| (mm * UNITS_PER_MM).round() as u32;
    let (input, duplex) = match req.source {
        Source::Flatbed => ("Platen", ""),
        Source::Adf => ("Feeder", ""),
        Source::AdfDuplex => ("Feeder", "\n  <scan:Duplex>true</scan:Duplex>"),
        Source::Film => return Err(Error::new(ErrorKind::Rejected, "eSCL has no film source")),
    };
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScanSettings xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:Version>2.6</pwg:Version>
  <pwg:ScanRegions>
    <pwg:ScanRegion>
      <pwg:ContentRegionUnits>escl:ThreeHundredthsOfInches</pwg:ContentRegionUnits>
      <pwg:XOffset>{}</pwg:XOffset>
      <pwg:YOffset>{}</pwg:YOffset>
      <pwg:Width>{}</pwg:Width>
      <pwg:Height>{}</pwg:Height>
    </pwg:ScanRegion>
  </pwg:ScanRegions>
  <pwg:InputSource>{input}</pwg:InputSource>{duplex}
  <scan:ColorMode>{mode}</scan:ColorMode>
  <scan:XResolution>{res}</scan:XResolution>
  <scan:YResolution>{res}</scan:YResolution>
  <pwg:DocumentFormat>{format}</pwg:DocumentFormat>
  <scan:DocumentFormatExt>{format}</scan:DocumentFormatExt>
</scan:ScanSettings>
"#,
        u(x),
        u(y),
        u(w),
        u(h),
        res = req.resolution
    );
    Ok((xml, format))
}

/// The `ScanSettings` document for a request.
pub fn scan_settings(req: &ScanRequest, src: &EsclSource) -> Result<String, Error> {
    scan_settings_with_format(req, src).map(|(xml, _)| xml)
}

// ---------------------------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------------------------

struct Escl {
    base: String,
    caps: Option<EsclCaps>,
}

impl Escl {
    fn caps(&mut self) -> Result<&EsclCaps, Error> {
        if self.caps.is_none() {
            self.caps = Some(fetch_caps(&self.base)?);
        }
        Ok(self.caps.as_ref().unwrap())
    }

    fn job_url(&self, location: &str) -> String {
        if location.starts_with("http://") || location.starts_with("https://") {
            return location.trim_end_matches('/').to_owned();
        }
        // Relative: keep scheme://host:port of the base.
        let origin_end = self.base.find("://").map(|i| self.base[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(self.base.len())).unwrap_or(0);
        format!("{}{}", &self.base[..origin_end], location.trim_end_matches('/'))
    }
}

/// Hard upper bound on one encoded eSCL HTTP page response (256 MiB) so malformed or
/// runaway responses cannot exhaust host RAM before decode.
const MAX_ESCL_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;

impl Scanner for Escl {
    fn capabilities(&mut self) -> Result<Capabilities, Error> {
        Ok(Capabilities { sources: self.caps()?.sources.iter().map(|s| s.caps.clone()).collect() })
    }

    fn feeder_loaded(&mut self) -> Option<bool> {
        let xml = agent(Duration::from_secs(3)).get(&format!("{}/ScannerStatus", self.base)).call().ok()?.into_string().ok()?;
        adf_loaded(&xml)
    }

    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
        self.scan_with_meta(req, cancel, progress).map(|v| v.into_iter().map(|(img, _)| img).collect())
    }

    fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut pages = Vec::new();
        let route = Route { transport: Transport::EsclNetwork, address: self.base.clone() };
        self.scan_incremental(0, &route, req, cancel, progress, &mut |p| {
            pages.push((p.image, p.meta));
            Ok(())
        })?;
        Ok(pages)
    }

    fn scan_incremental(
        &mut self,
        job_id: u64,
        route: &Route,
        req: &ScanRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
        on_page: &mut dyn FnMut(crate::DeliveredPage) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let src = self.caps()?.sources.iter().find(|s| s.caps.source == req.source).cloned().ok_or_else(|| Error::new(ErrorKind::Rejected, format!("no {} on this device", req.source.label())))?;
        let (settings, negotiated_format) = scan_settings_with_format(req, &src)?;
        let http = agent(Duration::from_secs(120));
        let resp = http.post(&format!("{}/ScanJobs", self.base)).set("Content-Type", "text/xml").send_string(&settings).map_err(|e| http_err(e, "scan job"))?;
        let location = resp.header("Location").ok_or_else(|| Error::new(ErrorKind::Protocol, "scan job created without a Location"))?.to_owned();
        let job = self.job_url(&location);
        progress(Progress::Started);
        let mut delivered = 0usize;
        let req_bits = if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth };
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = http.delete(&job).call();
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            match http.get(&format!("{job}/NextDocument")).call() {
                Ok(r) => {
                    if let Some(cl) = r.header("Content-Length").and_then(|v| v.parse::<u64>().ok()) {
                        if cl > MAX_ESCL_RESPONSE_BYTES {
                            let _ = http.delete(&job).call();
                            return Err(Error::new(ErrorKind::Protocol, format!("eSCL page exceeds {} MiB limit ({cl} bytes)", MAX_ESCL_RESPONSE_BYTES >> 20)));
                        }
                    }
                    let mut bytes = Vec::new();
                    let mut limited = r.into_reader().take(MAX_ESCL_RESPONSE_BYTES + 1);
                    limited.read_to_end(&mut bytes).map_err(|e| Error::new(ErrorKind::Unreachable, format!("page download: {e}")))?;
                    if bytes.len() as u64 > MAX_ESCL_RESPONSE_BYTES {
                        let _ = http.delete(&job).call();
                        return Err(Error::new(ErrorKind::Protocol, format!("eSCL page exceeded {} MiB response cap", MAX_ESCL_RESPONSE_BYTES >> 20)));
                    }
                    let (img, mut meta) = decode_native(&bytes)?;
                    drop(bytes); // Release encoded HTTP response before handing off or requesting next page.
                    if negotiated_format == "image/jpeg" {
                        meta.lossy_transport = true;
                    }
                    meta.reconcile_request(req.resolution, req_bits, route.transport.label());
                    let sequence = delivered + 1;
                    progress(Progress::Page(sequence));
                    if let Err(e) = on_page(crate::DeliveredPage {
                        job_id,
                        sequence,
                        side: crate::PageSide::for_request(req.source, sequence),
                        route: route.clone(),
                        image: img,
                        meta,
                    }) {
                        let _ = http.delete(&job).call();
                        return Err(e);
                    }
                    delivered += 1;
                    if req.source == Source::Flatbed {
                        break;
                    }
                }
                // No more pages.
                Err(ureq::Error::Status(404, _)) if delivered > 0 => break,
                Err(ureq::Error::Status(404, _)) if matches!(req.source, Source::Adf | Source::AdfDuplex) => {
                    return Err(Error::new(ErrorKind::NoDocument, "the feeder is empty"));
                }
                // Still scanning: some devices answer 503 until the page is ready.
                Err(ureq::Error::Status(503, _)) => std::thread::sleep(Duration::from_millis(500)),
                Err(e) => return Err(http_err(e, "page")),
            }
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests;
