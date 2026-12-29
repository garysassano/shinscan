//! TWAIN route (DESIGN §5): drives the `shinscan-twain` helper, one process per operation. Two
//! helpers may sit beside the app: `shinscan-twain.exe` (64-bit: sources installed with the
//! TWAIN 2 manager, TWAINDSM.dll) and `shinscan-twain32.exe` (32-bit: older and 32-bit-only
//! drivers, through TWAINDSM.dll or Windows' twain_32.dll). A driver that hangs is killed after a
//! timeout; one that crashes takes only its helper down.
//!
//! Windows' own WIA-to-TWAIN bridge sources ("WIA-…") are skipped: they reach the same devices as
//! the WIA route, less well. `SHINSCAN_TWAIN_WIA=1` keeps them (for testing the route without a
//! vendor TWAIN driver).

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{
    Backend, Capabilities, ColorMode, DepthProvenance, DpiProvenance, Error, ErrorKind, Found,
    Image16, NativeImage, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceColorModel,
    SourceFacts, Transport,
};

/// Caps and listing open the driver; a healthy one answers well within this.
const QUERY_TIMEOUT: Duration = Duration::from_secs(45);

/// The helpers present beside this program (or in `SHINSCAN_TWAIN_DIR`): (address prefix, path).
fn helpers() -> Vec<(&'static str, PathBuf)> {
    let dir = std::env::var_os("SHINSCAN_TWAIN_DIR").map(PathBuf::from).or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())));
    let Some(dir) = dir else { return Vec::new() };
    [("64", "shinscan-twain.exe"), ("32", "shinscan-twain32.exe")].into_iter().map(|(b, n)| (b, dir.join(n))).filter(|(_, p)| p.is_file()).collect()
}

fn helper(bits: &str) -> Result<PathBuf, Error> {
    helpers().into_iter().find(|(b, _)| *b == bits).map(|(_, p)| p).ok_or_else(|| Error::new(ErrorKind::Unreachable, format!("the {bits}-bit TWAIN helper is missing")))
}

fn spawn(exe: &PathBuf, args: &[String]) -> Result<Child, Error> {
    let mut c = Command::new(exe);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.spawn().map_err(|e| Error::new(ErrorKind::Unreachable, format!("TWAIN helper: {e}")))
}

/// Runs a query to the end and returns its text lines (killed after `QUERY_TIMEOUT`).
fn query(exe: &PathBuf, args: &[String]) -> Result<Vec<String>, Error> {
    let mut child = spawn(exe, args)?;
    let out = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let lines: Vec<String> = BufReader::new(out).lines().map_while(Result::ok).collect();
        let _ = tx.send(lines);
    });
    match rx.recv_timeout(QUERY_TIMEOUT) {
        Ok(lines) => {
            let _ = child.wait();
            if let Some(e) = lines.iter().find_map(|l| l.strip_prefix("E ")) {
                return Err(error(e));
            }
            Ok(lines)
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(Error::new(ErrorKind::Unreachable, "the TWAIN driver didn't answer"))
        }
    }
}

/// `E <kind> <message>` from the helper.
fn error(e: &str) -> Error {
    let (kind, msg) = e.split_once(' ').unwrap_or((e, ""));
    let kind = match kind {
        "Busy" => ErrorKind::Busy,
        "Rejected" => ErrorKind::Rejected,
        "NoDocument" => ErrorKind::NoDocument,
        "Cancelled" => ErrorKind::Cancelled,
        "Protocol" => ErrorKind::Protocol,
        _ => ErrorKind::Unreachable,
    };
    Error::new(kind, format!("TWAIN: {msg}"))
}

pub struct TwainBackend;

impl Backend for TwainBackend {
    fn transport(&self) -> Transport {
        Transport::Twain
    }

    fn discover(&self, _timeout: Duration) -> Vec<Found> {
        let keep_wia = std::env::var_os("SHINSCAN_TWAIN_WIA").is_some();
        let mut found: Vec<Found> = Vec::new();
        for (bits, exe) in helpers() {
            let Ok(lines) = query(&exe, &["list".to_owned()]) else { continue };
            for l in lines {
                let f: Vec<&str> = l.split('\t').collect();
                let [_, name, maker, ..] = f[..] else { continue };
                if f[0] != "S" || (name.starts_with("WIA-") && !keep_wia) {
                    continue;
                }
                // The same driver in both managers: the 64-bit one is listed first and kept.
                if found.iter().any(|x| x.model == name) {
                    continue;
                }
                found.push(Found {
                    identity: format!("twain:{name}"),
                    make: maker.to_owned(),
                    model: name.to_owned(),
                    route: Route { transport: Transport::Twain, address: format!("{bits}|{name}") },
                });
            }
        }
        found
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        let (bits, name) = route.address.split_once('|').ok_or_else(|| Error::new(ErrorKind::Protocol, "bad TWAIN address"))?;
        Ok(Box::new(TwainScanner { exe: helper(bits)?, name: name.to_owned() }))
    }
}

struct TwainScanner {
    exe: PathBuf,
    name: String,
}

/// The capabilities from the helper's `caps` lines.
fn parse_caps(lines: &[String]) -> Capabilities {
    let field = |k: &str| lines.iter().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('\t'))).unwrap_or("");
    let nums = |k: &str| field(k).split(',').filter_map(|v| v.trim().parse::<u32>().ok()).collect::<Vec<_>>();
    let mut resolutions = nums("R");
    resolutions.sort();
    resolutions.dedup();
    let color_modes: Vec<ColorMode> = field("M")
        .split(',')
        .filter_map(|m| match m {
            "color" => Some(ColorMode::Color),
            "gray" => Some(ColorMode::Gray),
            "bw" => Some(ColorMode::BlackWhite),
            _ => None,
        })
        .collect();
    let bit_depths: Vec<u8> = nums("B").into_iter().map(|b| b as u8).collect();
    let mut area = field("A").split('\t').filter_map(|v| v.parse::<f32>().ok());
    let (w, h) = (area.next().unwrap_or(8.5) * 25.4, area.next().unwrap_or(11.69) * 25.4);
    let flag = |k: &str| field(k) == "1";
    let mut sources = vec![Source::Flatbed];
    if flag("F") {
        sources.push(Source::Adf);
    }
    if flag("D") {
        sources.push(Source::AdfDuplex);
    }
    if flag("T") {
        sources.push(Source::Film);
    }
    Capabilities {
        sources: sources
            .into_iter()
            .map(|source| SourceCaps {
                source,
                resolutions: if resolutions.is_empty() { vec![300] } else { resolutions.clone() },
                color_modes: if color_modes.is_empty() { vec![ColorMode::Color] } else { color_modes.clone() },
                bit_depths: if bit_depths.is_empty() { vec![8] } else { bit_depths.clone() },
                max_area_mm: (w, h),
                infrared: false,
                profiles: Vec::new(),
            })
            .collect(),
    }
}

/// What the scan's reader thread passes on.
enum Msg {
    Progress(f32),
    Page(Result<(NativeImage, SourceFacts), String>),
    Error(String),
    Done,
}

/// Hard upper bound for one TWAIN helper image payload (512 MiB).
const MAX_TWAIN_PAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TWAIN_DIM: u32 = 65_535;

fn validate_twain_header(w: f64, hh: f64, ch: f64, bits: f64, n: f64) -> Result<(u32, u32, usize, u8, usize), String> {
    if !w.is_finite() || !hh.is_finite() || !ch.is_finite() || !bits.is_finite() || !n.is_finite() {
        return Err("non-finite TWAIN header values".into());
    }
    if w < 1.0 || hh < 1.0 || w > MAX_TWAIN_DIM as f64 || hh > MAX_TWAIN_DIM as f64 {
        return Err(format!("invalid TWAIN dimensions {w}×{hh}"));
    }
    let (w_u32, h_u32) = (w as u32, hh as u32);
    let ch_u = ch as usize;
    if !matches!(ch_u, 1 | 3 | 4) {
        return Err(format!("unsupported TWAIN channel count {ch_u}"));
    }
    let bits_u8 = bits.round().clamp(1.0, 16.0) as u8;
    if !matches!(bits_u8, 1 | 8 | 16) {
        return Err(format!("unsupported TWAIN bit depth {bits_u8}"));
    }
    if n < 0.0 || n > MAX_TWAIN_PAGE_BYTES as f64 {
        return Err(format!("TWAIN payload length {n} exceeds {} MiB limit", MAX_TWAIN_PAGE_BYTES >> 20));
    }
    let n_usize = n as usize;
    let bps = if bits_u8 == 16 { 2u64 } else { 1u64 };
    let expected = (w_u32 as u64)
        .checked_mul(h_u32 as u64)
        .and_then(|px| px.checked_mul(ch_u as u64))
        .and_then(|s| s.checked_mul(bps))
        .ok_or("TWAIN payload size overflow")?;
    if (n_usize as u64) != expected {
        return Err(format!("TWAIN payload length {n_usize} != expected {expected} for {w_u32}×{h_u32}×{ch_u} ({bits_u8}-bit)"));
    }
    Ok((w_u32, h_u32, ch_u, bits_u8, n_usize))
}

fn read_scan(out: impl Read, tx: mpsc::SyncSender<Msg>) {
    let mut r = BufReader::new(out);
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) | Err(_) => {
                let _ = tx.send(Msg::Error("the TWAIN helper stopped".into()));
                return;
            }
            Ok(_) => {}
        }
        let l = line.trim_end();
        if let Some(p) = l.strip_prefix("P ") {
            let _ = tx.send(Msg::Progress(p.parse().unwrap_or(0.0)));
        } else if let Some(h) = l.strip_prefix("I ") {
            let v: Vec<f64> = h.split(' ').filter_map(|x| x.parse().ok()).collect();
            let [w, hh, ch, bits, dpi, n] = v[..] else {
                let _ = tx.send(Msg::Error("bad image header from the TWAIN helper".into()));
                return;
            };
            let (w, hh, ch, bits_u8, n_usize) = match validate_twain_header(w, hh, ch, bits, n) {
                Ok(parsed) => parsed,
                Err(e) => {
                    let _ = tx.send(Msg::Page(Err(e)));
                    return;
                }
            };
            let mut data = Vec::new();
            if data.try_reserve_exact(n_usize).is_err() {
                let _ = tx.send(Msg::Page(Err(format!("cannot allocate {n_usize} bytes for TWAIN page"))));
                return;
            }
            data.resize(n_usize, 0);
            if r.read_exact(&mut data).is_err() {
                let _ = tx.send(Msg::Error("the TWAIN helper stopped mid-page".into()));
                return;
            }
            let img = if bits_u8 == 16 {
                let s: Vec<u16> = data.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
                drop(data);
                Image16::from_samples(w, hh, ch, shinscan_image::Samples::U16(&s))
            } else {
                let res = Image16::from_samples(w, hh, ch, shinscan_image::Samples::U8(&data));
                drop(data);
                res
            };
            let color_model = match (ch, bits_u8) {
                (1, 1) => SourceColorModel::BlackWhite,
                (1, _) => SourceColorModel::Gray,
                _ => SourceColorModel::Rgb,
            };
            let (dpi_val, dpi_provenance) = match SourceFacts::valid_dpi(dpi as f32) {
                Some(d) => (d, DpiProvenance::Confirmed),
                None => (shinscan_image::DEFAULT_ASSUMED_DPI, DpiProvenance::Assumed),
            };
            let meta = SourceFacts {
                dpi_x: dpi_val,
                dpi_y: dpi_val,
                dpi_provenance,
                requested_dpi: None,
                bits_per_sample: bits_u8,
                depth_provenance: DepthProvenance::Confirmed,
                requested_bits: None,
                color_model,
                route: Some(Transport::Twain.label().into()),
                lossy_transport: false,
                source_note: None,
                pdf_page_mm: None,
                icc_profile: None,
            };
            if tx.send(Msg::Page(img.map(|im| (NativeImage::from_rgba16_with_facts(&im, &meta), meta)))).is_err() {
                return;
            }
        } else if let Some(e) = l.strip_prefix("E ") {
            let _ = tx.send(Msg::Error(e.to_owned()));
            return;
        } else if l == "D" {
            let _ = tx.send(Msg::Done);
            return;
        }
    }
}

impl Scanner for TwainScanner {
    fn capabilities(&mut self) -> Result<Capabilities, Error> {
        Ok(parse_caps(&query(&self.exe, &["caps".to_owned(), self.name.clone()])?))
    }

    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
        self.scan_with_meta(req, cancel, progress).map(|v| v.into_iter().map(|(img, _)| img).collect())
    }

    fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut pages = Vec::new();
        let route = Route { transport: Transport::Twain, address: self.name.clone() };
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
        let source = match req.source {
            Source::Flatbed => "flatbed",
            Source::Adf => "adf",
            Source::AdfDuplex => "duplex",
            Source::Film => "film",
        };
        let mode = match req.color_mode {
            ColorMode::Color => "color",
            ColorMode::Gray => "gray",
            ColorMode::BlackWhite => "bw",
        };
        let mut args = vec!["scan".to_owned(), self.name.clone(), source.into(), req.resolution.to_string(), mode.into(), req.bit_depth.to_string()];
        if let Some([x, y, w, h]) = req.area_mm {
            args.extend([x, y, w, h].map(|v| format!("{:.4}", v / 25.4)));
        }
        let mut child = spawn(&self.exe, &args)?;
        let out = child.stdout.take().expect("piped");
        // Bounded channel(1): helper cannot outrun downstream consumer/writer.
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || read_scan(out, tx));
        progress(Progress::Started);
        let mut delivered = 0usize;
        let mut last = Instant::now();
        let req_bits = if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth };
        let result = loop {
            if cancel.load(Ordering::Relaxed) {
                break Err(Error::new(ErrorKind::Cancelled, "Cancelled"));
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Msg::Progress(f)) => {
                    last = Instant::now();
                    progress(Progress::Fraction(f));
                }
                Ok(Msg::Page(Ok((img, mut meta)))) => {
                    last = Instant::now();
                    meta.reconcile_request(req.resolution, req_bits, Transport::Twain.label());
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
                        break Err(e);
                    }
                    delivered += 1;
                }
                Ok(Msg::Page(Err(e))) => break Err(Error::new(ErrorKind::Protocol, format!("TWAIN: {e}"))),
                Ok(Msg::Error(e)) => {
                    let err = error(&e);
                    // A feeder running out after some pages is the normal end.
                    break if err.kind == ErrorKind::NoDocument && delivered > 0 { Ok(()) } else { Err(err) };
                }
                Ok(Msg::Done) => break Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) if last.elapsed() > Duration::from_secs(240) => break Err(Error::new(ErrorKind::Unreachable, "the TWAIN driver stopped answering")),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Error::new(ErrorKind::Protocol, "the TWAIN helper stopped")),
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        result.map(|()| delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_lines_become_capabilities() {
        let lines: Vec<String> = ["R\t75,100,150,300,600,1200", "M\tcolor,gray,bw", "B\t8,16", "F\t1", "D\t0", "T\t1", "A\t8.5\t11.7", "L\t1", "D"].map(String::from).to_vec();
        let c = parse_caps(&lines);
        assert_eq!(c.sources.iter().map(|s| s.source).collect::<Vec<_>>(), [Source::Flatbed, Source::Adf, Source::Film]);
        let f = &c.sources[0];
        assert_eq!(f.resolutions, [75, 100, 150, 300, 600, 1200]);
        assert_eq!(f.bit_depths, [8, 16]);
        assert_eq!(f.color_modes, [ColorMode::Color, ColorMode::Gray, ColorMode::BlackWhite]);
        assert!((f.max_area_mm.0 - 215.9).abs() < 0.1);
    }

    /// Against real hardware: `SHINSCAN_TWAIN_LIVE=1 SHINSCAN_TWAIN_WIA=1
    /// SHINSCAN_TWAIN_DIR=target/release cargo test -p shinscan-devices twain_live`. Scans a
    /// 50 × 25 mm corner of the glass at 100 dpi in colour and keeps nothing but its size.
    #[test]
    fn twain_live() {
        if std::env::var_os("SHINSCAN_TWAIN_LIVE").is_none() {
            return;
        }
        let b = TwainBackend;
        let found = b.discover(Duration::from_secs(1));
        eprintln!("found {:?}", found.iter().map(|f| (&f.model, &f.route.address)).collect::<Vec<_>>());
        let f = found.first().expect("a TWAIN source");
        let mut sc = b.open(&f.route).unwrap();
        let caps = sc.capabilities().unwrap();
        eprintln!("sources {:?}", caps.sources.iter().map(|s| s.source).collect::<Vec<_>>());
        let req = ScanRequest { source: Source::Flatbed, resolution: 100, color_mode: ColorMode::Color, bit_depth: 8, area_mm: Some([0.0, 0.0, 50.8, 25.4]) };
        let mut steps = 0;
        let pages = sc.scan(&req, &AtomicBool::new(false), &mut |_| steps += 1).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!((pages[0].width, pages[0].height), (200, 100));
        assert!(steps >= 2);
    }

    #[test]
    fn helper_errors_keep_their_kind() {
        assert_eq!(error("NoDocument the feeder is empty").kind, ErrorKind::NoDocument);
        assert_eq!(error("Rejected the source refused 4800 dpi").kind, ErrorKind::Rejected);
        assert_eq!(error("whatever").kind, ErrorKind::Unreachable);
    }
}
