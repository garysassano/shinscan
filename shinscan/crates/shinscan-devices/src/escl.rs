//! eSCL (AirScan / Mopria) over HTTP (`_uscan._tcp`) and HTTPS (`_uscans._tcp`): discovery by
//! mDNS or user-entered IP/URL, capabilities from `ScannerCapabilities`, scans through `ScanJobs`.
//!
//! Uses `rune-http` + OS-native TLS (`escl_tls`) so self-signed factory scanner certificates work
//! on local networks across Windows, macOS, and Linux with zero bundled OpenSSL/rustls crates.

use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rune_http::{Client, ClientConfig, Method, ProxyConfig, Request, Response};
use shinscan_image::NativeImage;

use crate::decode::decode_native;
use crate::escl_tls::EsclTlsConnector;
use crate::{Backend, Capabilities, CaptureProfile, ColorMode, Error, ErrorKind, Found, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceFacts, Transport};

const SERVICE_HTTP: &str = "_uscan._tcp.local.";
const SERVICE_HTTPS: &str = "_uscans._tcp.local.";
/// eSCL measures lengths in 1/300 inch.
const UNITS_PER_MM: f32 = 300.0 / 25.4;

pub struct EsclBackend {
    /// Base URLs or hostnames/IPs typed in by the user (e.g. `192.168.1.50` or
    /// `https://192.168.1.50:443/eSCL`), shared so the UI can add/remove them live.
    manual: Arc<RwLock<Vec<String>>>,
    /// Browse the local network with mDNS (`_uscan._tcp` and `_uscans._tcp`).
    pub mdns: bool,
}

impl Default for EsclBackend {
    fn default() -> Self {
        Self { manual: Arc::new(RwLock::new(Vec::new())), mdns: true }
    }
}

impl EsclBackend {
    pub fn with_manual(urls: Vec<String>, mdns: bool) -> Self {
        Self { manual: Arc::new(RwLock::new(urls)), mdns }
    }

    pub fn shared_manual(&self) -> Arc<RwLock<Vec<String>>> {
        Arc::clone(&self.manual)
    }

    pub fn manual_urls(&self) -> Vec<String> {
        self.manual.read().map(|v| v.clone()).unwrap_or_default()
    }

    pub fn set_manual(&self, urls: Vec<String>) {
        if let Ok(mut guard) = self.manual.write() {
            *guard = urls;
        }
    }

    pub fn add_manual(&self, entry: String) {
        let trimmed = entry.trim().trim_end_matches('/').to_owned();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.manual.write() {
            if !guard.iter().any(|existing| existing.eq_ignore_ascii_case(&trimmed)) {
                guard.push(trimmed);
            }
        }
    }

    pub fn remove_manual(&self, entry: &str) {
        if let Ok(mut guard) = self.manual.write() {
            guard.retain(|existing| !existing.eq_ignore_ascii_case(entry.trim()));
        }
    }
}

/// Normalizes a user-typed scanner address (bare IP, hostname, `host:port`, or full URL) into
/// candidate eSCL base URLs to probe.
pub fn normalize_manual_candidates(raw: &str) -> Vec<String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return Vec::new();
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        let has_path = s.find("://").and_then(|i| s[i + 3..].find('/')).is_some();
        if has_path {
            return vec![s.to_owned()];
        }
        return vec![format!("{s}/eSCL"), s.to_owned()];
    }
    // Bare host / IP / host:port
    let has_port = if s.starts_with('[') {
        s.find("]:").is_some()
    } else {
        s.matches(':').count() == 1
    };
    let host_part = if s.contains(':') && !s.starts_with('[') && !has_port {
        format!("[{s}]")
    } else {
        s.to_owned()
    };
    if has_port {
        vec![format!("https://{host_part}/eSCL"), format!("http://{host_part}/eSCL")]
    } else {
        vec![
            format!("https://{host_part}/eSCL"),
            format!("http://{host_part}:8080/eSCL"),
            format!("http://{host_part}/eSCL"),
        ]
    }
}

fn http_client(connect_timeout: Duration, total_timeout: Duration) -> Client {
    let cfg = ClientConfig::new()
        .connect_timeout(Some(connect_timeout))
        .header_timeout(Some(total_timeout))
        .timeout(Some(total_timeout))
        .proxy(ProxyConfig::None);
    Client::with_config(cfg).with_tls(Arc::new(EsclTlsConnector))
}

fn send_req(req: Request, connect_timeout: Duration, total_timeout: Duration, what: &str) -> Result<Response, Error> {
    let client = http_client(connect_timeout, total_timeout);
    client.send(&req).map_err(|e| match e {
        rune_http::Error::Tls(msg) => Error::new(ErrorKind::Unreachable, format!("{what} TLS: {msg}")),
        rune_http::Error::Io(io_e) => Error::new(ErrorKind::Unreachable, format!("{what}: {io_e}")),
        rune_http::Error::InvalidUrl(msg) => Error::new(ErrorKind::Rejected, format!("{what}: invalid URL ({msg})")),
        other => Error::new(ErrorKind::Protocol, format!("{what}: {other}")),
    })
}

fn read_text_capped(resp: Response, cap: usize, what: &str) -> Result<String, Error> {
    let (_, _, body) = resp.into_parts();
    let mut bytes = Vec::new();
    body.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("{what}: {e}")))?;
    if bytes.len() > cap {
        return Err(Error::new(ErrorKind::Protocol, format!("{what}: response exceeded {cap} bytes")));
    }
    String::from_utf8(bytes).map_err(|e| Error::new(ErrorKind::Protocol, format!("{what}: UTF-8: {e}")))
}

fn status_err(status: u16, resp: Response, what: &str) -> Error {
    let kind = match status {
        503 | 409 => ErrorKind::Busy,
        400 | 415 | 422 => ErrorKind::Rejected,
        _ => ErrorKind::Protocol,
    };
    let body = read_text_capped(resp, 4096, what).unwrap_or_default();
    let excerpt: String = body.trim().chars().take(200).collect();
    Error::new(kind, format!("{what}: HTTP {status} {excerpt}"))
}

/// The feeder's state from a `ScannerStatus` document (`None` when it doesn't say).
pub fn adf_loaded(status_xml: &str) -> Option<bool> {
    match status_xml.split("AdfState>").nth(1)?.split('<').next()?.trim() {
        "ScannerAdfLoaded" => Some(true),
        "ScannerAdfEmpty" => Some(false),
        _ => None,
    }
}

fn fetch_caps(base: &str, timeout: Duration) -> Result<EsclCaps, Error> {
    let url = format!("{base}/ScannerCapabilities");
    let resp = send_req(Request::get(url), Duration::from_secs(2).min(timeout), timeout, "capabilities")?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(status_err(status, resp, "capabilities"));
    }
    let xml = read_text_capped(resp, 1024 * 1024, "capabilities")?;
    parse_caps(&xml)
}

/// Probes one eSCL base URL and constructs a [`Found`] record. When `require_caps` is true,
/// endpoints that fail `ScannerCapabilities` are skipped (used for port probing and multi-scheme
/// manual candidates).
pub(crate) fn probe_escl_found(
    base: &str,
    uuid: Option<String>,
    name: String,
    transport: Transport,
    require_caps: bool,
) -> Option<Found> {
    let caps = fetch_caps(base, Duration::from_secs(4)).ok();
    if require_caps && caps.is_none() {
        return None;
    }
    let uuid = uuid.or_else(|| caps.as_ref().and_then(|c| c.uuid.clone()));
    let model = caps.as_ref().map(|c| c.make_and_model.clone()).filter(|m| !m.is_empty()).unwrap_or(name);
    Some(Found {
        identity: uuid.map(|u| format!("uuid:{}", normalise_uuid(&u))).unwrap_or_else(|| base.to_owned()),
        make: String::new(),
        model: if model.is_empty() { base.to_owned() } else { model },
        route: Route { transport, address: base.to_owned() },
    })
}

pub(crate) fn open_escl_scanner(base: &str, transport: Transport) -> Result<Box<dyn Scanner>, Error> {
    Ok(Box::new(Escl { base: base.to_owned(), transport, caps: None }))
}

impl Backend for EsclBackend {
    fn transport(&self) -> Transport {
        Transport::EsclNetwork
    }

    fn discover(&self, timeout: Duration) -> Vec<Found> {
        let mut bases: Vec<(String, Option<String>, String, bool)> = Vec::new(); // (base, uuid, name, require_caps)
        if self.mdns {
            for (base, uuid, name) in browse_mdns(timeout, false) {
                bases.push((base, uuid, name, false));
            }
        }
        for raw in self.manual_urls() {
            let candidates = normalize_manual_candidates(&raw);
            let multi = candidates.len() > 1;
            for c in candidates {
                bases.push((c, None, String::new(), multi));
            }
        }
        let mut out = Vec::new();
        let mut seen_bases = Vec::new();
        for (base, uuid, name, require_caps) in bases {
            if seen_bases.contains(&base) {
                continue;
            }
            seen_bases.push(base.clone());
            if let Some(found) = probe_escl_found(&base, uuid, name, Transport::EsclNetwork, require_caps) {
                out.push(found);
            }
        }
        out
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        open_escl_scanner(&route.address, Transport::EsclNetwork)
    }
}

fn normalise_uuid(u: &str) -> String {
    u.trim().trim_start_matches("urn:").trim_start_matches("uuid:").to_lowercase()
}

/// mDNS browse for `_uscan._tcp` and `_uscans._tcp` returning loopback-only entries (IPP-over-USB).
pub(crate) fn browse_loopback_escl(timeout: Duration) -> Vec<(String, Option<String>, String)> {
    browse_mdns(timeout, true)
}

/// mDNS browse for both `_uscan._tcp` (HTTP) and `_uscans._tcp` (HTTPS).
/// When `loopback_only` is true, returns only loopback IP advertisements (used by `EsclUsbBackend`);
/// otherwise skips loopback addresses so network eSCL never mislabels local USB bridges.
fn browse_mdns(timeout: Duration, loopback_only: bool) -> Vec<(String, Option<String>, String)> {
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return Vec::new() };
    let rx_http = daemon.browse(SERVICE_HTTP).ok();
    let rx_https = daemon.browse(SERVICE_HTTPS).ok();
    let end = Instant::now() + timeout;
    let mut out: Vec<(String, Option<String>, String)> = Vec::new();

    let mut ingest = |info: mdns_sd::ServiceInfo, scheme: &str| {
        let addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
        let filtered: Vec<IpAddr> = addrs.into_iter().filter(|a| a.is_loopback() == loopback_only).collect();
        let Some(ip) = filtered.iter().find(|a| a.is_ipv4()).or(filtered.first()) else { return };
        let host = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
        let rs = info.get_property_val_str("rs").unwrap_or("eSCL").trim_matches('/').to_owned();
        let base = if rs.is_empty() {
            format!("{scheme}://{host}:{}", info.get_port())
        } else {
            format!("{scheme}://{host}:{}/{rs}", info.get_port())
        };
        let uuid = info.get_property_val_str("uuid").map(str::to_owned);
        let name = info
            .get_property_val_str("ty")
            .map(str::to_owned)
            .unwrap_or_else(|| info.get_fullname().split('.').next().unwrap_or_default().to_owned());
        if !out.iter().any(|(b, _, _)| *b == base) {
            out.push((base, uuid, name));
        }
    };

    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let slice = left.min(Duration::from_millis(60));
        let mut any_open = false;
        if let Some(rx) = &rx_https {
            any_open = true;
            match rx.recv_timeout(slice / 2) {
                Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => ingest(info, "https"),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        if let Some(rx) = &rx_http {
            any_open = true;
            match rx.recv_timeout(slice / 2) {
                Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => ingest(info, "http"),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        if !any_open {
            break;
        }
    }
    let _ = daemon.shutdown();
    // Prefer HTTPS routes ahead of plain HTTP when both are advertised on the same device.
    out.sort_by_key(|(b, _, _)| if b.starts_with("https://") { 0u8 } else { 1u8 });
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
    let format = ["image/png", "image/jpeg"]
        .into_iter()
        .find(|f| src.formats.iter().any(|x| x == f))
        .ok_or_else(|| Error::new(ErrorKind::Rejected, "device offers no PNG or JPEG output"))?;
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
    transport: Transport,
    caps: Option<EsclCaps>,
}

impl Escl {
    fn caps(&mut self) -> Result<&EsclCaps, Error> {
        if self.caps.is_none() {
            self.caps = Some(fetch_caps(&self.base, Duration::from_secs(10))?);
        }
        Ok(self.caps.as_ref().unwrap())
    }

    fn job_url(&self, location: &str) -> String {
        if location.starts_with("http://") || location.starts_with("https://") {
            return location.trim_end_matches('/').to_owned();
        }
        let origin_end = self.base.find("://").map(|i| self.base[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(self.base.len())).unwrap_or(0);
        format!("{}{}", &self.base[..origin_end], location.trim_end_matches('/'))
    }

    fn delete_job(&self, job: &str) {
        let _ = send_req(Request::new(Method::Delete, job), Duration::from_secs(3), Duration::from_secs(5), "cancel job");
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
        let resp = send_req(Request::get(format!("{}/ScannerStatus", self.base)), Duration::from_secs(2), Duration::from_secs(3), "status").ok()?;
        if !(200..300).contains(&resp.status()) {
            return None;
        }
        let xml = read_text_capped(resp, 64 * 1024, "status").ok()?;
        adf_loaded(&xml)
    }

    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
        self.scan_with_meta(req, cancel, progress).map(|v| v.into_iter().map(|(img, _)| img).collect())
    }

    fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut pages = Vec::new();
        let route = Route { transport: self.transport, address: self.base.clone() };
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
        let src = self
            .caps()?
            .sources
            .iter()
            .find(|s| s.caps.source == req.source)
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::Rejected, format!("no {} on this device", req.source.label())))?;
        let (settings, negotiated_format) = scan_settings_with_format(req, &src)?;
        let post_req = Request::post(format!("{}/ScanJobs", self.base))
            .header("Content-Type", "text/xml")
            .body(settings.into_bytes());
        let resp = send_req(post_req, Duration::from_secs(5), Duration::from_secs(120), "scan job")?;
        if !(200..300).contains(&resp.status()) {
            return Err(status_err(resp.status(), resp, "scan job"));
        }
        let location = resp
            .headers()
            .get("Location")
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "scan job created without a Location"))?
            .to_owned();
        let job = self.job_url(&location);
        progress(Progress::Started);
        let mut delivered = 0usize;
        let req_bits = if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth };
        loop {
            if cancel.load(Ordering::Relaxed) {
                self.delete_job(&job);
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            let resp = send_req(Request::get(format!("{job}/NextDocument")), Duration::from_secs(5), Duration::from_secs(120), "page")?;
            let status = resp.status();
            match status {
                200..=299 => {
                    if let Some(cl) = resp.content_length() {
                        if cl > MAX_ESCL_RESPONSE_BYTES {
                            self.delete_job(&job);
                            return Err(Error::new(
                                ErrorKind::Protocol,
                                format!("eSCL page exceeds {} MiB limit ({cl} bytes)", MAX_ESCL_RESPONSE_BYTES >> 20),
                            ));
                        }
                    }
                    let (_, _, body) = resp.into_parts();
                    let mut bytes = Vec::new();
                    body.take(MAX_ESCL_RESPONSE_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|e| Error::new(ErrorKind::Unreachable, format!("page download: {e}")))?;
                    if bytes.len() as u64 > MAX_ESCL_RESPONSE_BYTES {
                        self.delete_job(&job);
                        return Err(Error::new(ErrorKind::Protocol, format!("eSCL page exceeded {} MiB response cap", MAX_ESCL_RESPONSE_BYTES >> 20)));
                    }
                    let (img, mut meta) = decode_native(&bytes)?;
                    drop(bytes);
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
                        self.delete_job(&job);
                        return Err(e);
                    }
                    delivered += 1;
                    if req.source == Source::Flatbed {
                        break;
                    }
                }
                404 if delivered > 0 => break,
                404 if matches!(req.source, Source::Adf | Source::AdfDuplex) => {
                    return Err(Error::new(ErrorKind::NoDocument, "the feeder is empty"));
                }
                503 => std::thread::sleep(Duration::from_millis(500)),
                _ => return Err(status_err(status, resp, "page")),
            }
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests;
