//! WIA 2.0 (Windows Image Acquisition): any scanner with a Windows driver.
//!
//! COM objects never leave the thread that made them: every call creates the device manager
//! and device on the calling thread, and a scan runs its whole transfer on one worker thread
//! that sends progress and pages back over a channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use shinscan_image::NativeImage;
use windows::Win32::Devices::ImageAcquisition::*;
use windows::Win32::Foundation::{HGLOBAL, S_FALSE};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPSPEC, PROPSPEC_0, PROPVARIANT, PRSPEC_PROPID, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, STREAM_SEEK_SET};
use windows::Win32::System::Variant::{VT_BSTR, VT_I4, VT_UI4, VT_VECTOR};
use windows::core::{BSTR, GUID, Interface, implement};

use crate::{Backend, Capabilities, CaptureProfile, ColorMode, DepthProvenance, DpiProvenance, Error, ErrorKind, Found, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceColorModel, SourceFacts, Transport, decode_native};

const MM_PER_THOUSANDTH_INCH: f32 = 25.4 / 1000.0;
/// `WIA_DPS_DOCUMENT_HANDLING_STATUS` (root item) and its "paper in the feeder" bit. The HP
/// OfficeJet 5200 reads 3 with paper loaded and 2 once the feeder is empty.
const DOCUMENT_HANDLING_STATUS: u32 = 3087;
const STATUS_FEED_READY: i32 = 0x1;
const EMPTY_FEEDER: &str = "The feeder is empty. Load the pages printed side up, first page on top.";

/// The feeder's paper sensor (root item), `None` when the driver doesn't report it.
fn feeder_status(root: &IWiaItem2) -> Option<bool> {
    let ps = storage(root).ok()?;
    read_i32(&ps, DOCUMENT_HANDLING_STATUS).map(|s| s & STATUS_FEED_READY != 0)
}
const STANDARD_DPI: [u32; 11] = [75, 100, 150, 200, 300, 400, 600, 1200, 2400, 4800, 9600];

#[derive(Default)]
pub struct WiaBackend;

/// COM for this thread, released on drop if we initialised it.
struct Com(bool);
impl Com {
    fn init() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

fn manager() -> Result<IWiaDevMgr2, Error> {
    unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }.map_err(|e| err(e, "WIA service"))
}

/// WIA errors by what they mean for failover.
fn err(e: windows::core::Error, what: &str) -> Error {
    let code = e.code().0 as u32;
    let kind = match code {
        0x8021_0003 => ErrorKind::NoDocument,                              // WIA_ERROR_PAPER_EMPTY
        0x8021_0006 | 0x8021_0016 => ErrorKind::Busy,                      // BUSY, COVER_OPEN
        0x8021_0005 | 0x8021_0015 | 0x8021_000C => ErrorKind::Unreachable, // OFFLINE, NO_DEVICE_AVAILABLE, DEVICE_COMMUNICATION
        0x8007_0057 => ErrorKind::Rejected,                                // E_INVALIDARG
        _ => ErrorKind::Protocol,
    };
    Error::new(kind, format!("{what}: {} (0x{code:08X})", e.message()))
}

// ---------------------------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------------------------

fn spec(id: u32) -> PROPSPEC {
    PROPSPEC { ulKind: PRSPEC_PROPID, Anonymous: PROPSPEC_0 { propid: id } }
}

fn read_i32(ps: &IWiaPropertyStorage, id: u32) -> Option<i32> {
    unsafe {
        let mut v = PROPVARIANT::default();
        ps.ReadMultiple(1, &spec(id), &mut v).ok()?;
        let a = &v.Anonymous.Anonymous;
        let r = if a.vt == VT_I4 {
            Some(a.Anonymous.lVal)
        } else if a.vt == VT_UI4 {
            Some(a.Anonymous.ulVal as i32)
        } else {
            None
        };
        let _ = PropVariantClear(&mut v);
        r
    }
}

fn read_str(ps: &IWiaPropertyStorage, id: u32) -> Option<String> {
    unsafe {
        let mut v = PROPVARIANT::default();
        ps.ReadMultiple(1, &spec(id), &mut v).ok()?;
        let a = &v.Anonymous.Anonymous;
        let r = (a.vt == VT_BSTR).then(|| (*a.Anonymous.bstrVal).to_string());
        let _ = PropVariantClear(&mut v);
        r
    }
}

fn write_i32(ps: &IWiaPropertyStorage, id: u32, value: i32, what: &str) -> Result<(), Error> {
    unsafe {
        let mut v = PROPVARIANT::default();
        let a = &mut *v.Anonymous.Anonymous;
        a.vt = VT_I4;
        a.Anonymous.lVal = value;
        // propidNameFirst: any id at or above 2 that isn't used by a named property.
        ps.WriteMultiple(1, &spec(id), &v, 2).map_err(|e| err(e, &format!("setting {what} to {value}")))
    }
}

/// A property's allowed values.
#[derive(Debug, PartialEq)]
enum Valid {
    List(Vec<i32>),
    Range { min: i32, max: i32, step: i32 },
    Other,
}

fn valid(ps: &IWiaPropertyStorage, id: u32) -> Valid {
    unsafe {
        let (mut flags, mut v) = (0u32, PROPVARIANT::default());
        if ps.GetPropertyAttributes(1, &spec(id), &mut flags, &mut v).is_err() {
            return Valid::Other;
        }
        let a = &v.Anonymous.Anonymous;
        let out = if a.vt.0 & VT_VECTOR.0 != 0 && (a.vt.0 & !VT_VECTOR.0) == VT_I4.0 || (a.vt.0 & !VT_VECTOR.0) == VT_UI4.0 {
            let cal = a.Anonymous.cal;
            let vals: Vec<i32> = if cal.pElems.is_null() { Vec::new() } else { std::slice::from_raw_parts(cal.pElems, cal.cElems as usize).to_vec() };
            if flags & WIA_PROP_LIST != 0 && vals.len() > WIA_LIST_VALUES as usize {
                let n = (vals[WIA_LIST_COUNT as usize].max(0) as usize).min(vals.len() - WIA_LIST_VALUES as usize);
                Valid::List(vals[WIA_LIST_VALUES as usize..WIA_LIST_VALUES as usize + n].to_vec())
            } else if flags & WIA_PROP_RANGE != 0 && vals.len() > WIA_RANGE_STEP as usize {
                Valid::Range { min: vals[WIA_RANGE_MIN as usize], max: vals[WIA_RANGE_MAX as usize], step: vals[WIA_RANGE_STEP as usize].max(1) }
            } else {
                Valid::Other
            }
        } else {
            Valid::Other
        };
        let _ = PropVariantClear(&mut v);
        out
    }
}

fn values(v: Valid, standard: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = match v {
        Valid::List(l) => l.into_iter().filter(|&x| x > 0).map(|x| x as u32).collect(),
        Valid::Range { min, max, step } => standard.iter().copied().filter(|&x| x as i32 >= min && x as i32 <= max && (x as i32 - min) % step == 0).collect(),
        Valid::Other => Vec::new(),
    };
    out.sort();
    out.dedup();
    out
}

fn storage(item: &IWiaItem2) -> Result<IWiaPropertyStorage, Error> {
    item.cast().map_err(|e| err(e, "item properties"))
}

// ---------------------------------------------------------------------------------------------
// Devices and items
// ---------------------------------------------------------------------------------------------

impl Backend for WiaBackend {
    fn transport(&self) -> Transport {
        Transport::Wia
    }

    fn discover(&self, _: Duration) -> Vec<Found> {
        let _com = Com::init();
        let Ok(mgr) = manager() else { return Vec::new() };
        let Ok(list) = (unsafe { mgr.EnumDeviceInfo(WIA_DEVINFO_ENUM_LOCAL as i32) }) else { return Vec::new() };
        let mut out = Vec::new();
        loop {
            let mut info = [None];
            let mut got = 0;
            if unsafe { list.Next(1, info.as_mut_ptr(), &mut got) }.is_err() || got == 0 {
                break;
            }
            let Some(ps) = info[0].take() else { break };
            // GET_STIDEVICE_TYPE: the high word; 1 = scanner (cameras and video are 2 and 3).
            if read_i32(&ps, WIA_DIP_DEV_TYPE).map(|t| (t >> 16) & 0xffff) != Some(1) {
                continue;
            }
            let Some(id) = read_str(&ps, WIA_DIP_DEV_ID) else { continue };
            out.push(Found {
                identity: format!("wia:{id}"),
                make: read_str(&ps, WIA_DIP_VEND_DESC).unwrap_or_default(),
                model: read_str(&ps, WIA_DIP_DEV_NAME).unwrap_or_else(|| id.clone()),
                route: Route { transport: Transport::Wia, address: id },
            });
        }
        out
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        Ok(Box::new(Wia { id: route.address.clone() }))
    }
}

fn open_device(id: &str) -> Result<IWiaItem2, Error> {
    unsafe { manager()?.CreateDevice(0, &BSTR::from(id)) }.map_err(|e| err(e, "opening the scanner"))
}

fn source_of(category: &GUID) -> Option<Source> {
    match *category {
        c if c == WIA_CATEGORY_FLATBED => Some(Source::Flatbed),
        c if c == WIA_CATEGORY_FEEDER => Some(Source::Adf),
        c if c == WIA_CATEGORY_FILM => Some(Source::Film),
        _ => None,
    }
}

/// The root's direct children that are scan sources.
fn items(root: &IWiaItem2) -> Result<Vec<(Source, IWiaItem2)>, Error> {
    let list = unsafe { root.EnumChildItems(None) }.map_err(|e| err(e, "listing sources"))?;
    let mut out = Vec::new();
    loop {
        let mut item = [None];
        let mut got = 0;
        if unsafe { list.Next(1, item.as_mut_ptr(), &mut got) }.is_err() || got == 0 {
            break;
        }
        let Some(item) = item[0].take() else { break };
        if let Some(src) = unsafe { item.GetItemCategory() }.ok().as_ref().and_then(source_of) {
            out.push((src, item));
        }
    }
    Ok(out)
}

fn source_caps(src: Source, item: &IWiaItem2, root: &IWiaItem2) -> Result<SourceCaps, Error> {
    let ps = storage(item)?;
    let resolutions = values(valid(&ps, WIA_IPS_XRES), &STANDARD_DPI);
    let types = match valid(&ps, WIA_IPA_DATATYPE) {
        Valid::List(l) => l,
        _ => read_i32(&ps, WIA_IPA_DATATYPE).into_iter().collect(),
    };
    let mut color_modes = Vec::new();
    for (t, m) in [(WIA_DATA_COLOR, ColorMode::Color), (WIA_DATA_GRAYSCALE, ColorMode::Gray), (WIA_DATA_THRESHOLD, ColorMode::BlackWhite)] {
        if types.contains(&(t as i32)) {
            color_modes.push(m);
        }
    }
    // Depths depend on the data type: probe each supported mode so e.g. Gray16 never implies RGB48.
    let mut bit_depths = Vec::new();
    let mut mode_depths = Vec::new();
    for &m in &color_modes {
        if m == ColorMode::BlackWhite {
            mode_depths.push((m, 1));
            continue;
        }
        let wia_type = if m == ColorMode::Color { WIA_DATA_COLOR } else { WIA_DATA_GRAYSCALE };
        let mut found_for_mode = Vec::new();
        if write_i32(&ps, WIA_IPA_DATATYPE, wia_type as i32, "data type").is_ok() {
            let depths = values(valid(&ps, WIA_IPA_DEPTH), &[]);
            let (d8, d16) = if m == ColorMode::Color { (24, 48) } else { (8, 16) };
            if depths.contains(&d8) || depths.is_empty() {
                found_for_mode.push(8);
            }
            if depths.contains(&d16) {
                found_for_mode.push(16);
            }
        } else {
            found_for_mode.push(8);
        }
        for b in found_for_mode {
            mode_depths.push((m, b));
            if !bit_depths.contains(&b) {
                bit_depths.push(b);
            }
        }
    }
    bit_depths.sort();
    let rps = storage(root)?;
    let size = |id: u32| read_i32(&ps, id).or_else(|| read_i32(&rps, id)).unwrap_or(0) as f32 * MM_PER_THOUSANDTH_INCH;
    let mut max_area_mm = (size(WIA_IPS_MAX_HORIZONTAL_SIZE), size(WIA_IPS_MAX_VERTICAL_SIZE));
    if max_area_mm.0 <= 0.0 || max_area_mm.1 <= 0.0 {
        max_area_mm = (215.9, 297.0);
    }
    if resolutions.is_empty() {
        return Err(Error::new(ErrorKind::Protocol, format!("{} lists no resolutions", src.label())));
    }
    let profiles = vec![CaptureProfile { resolutions: resolutions.clone(), mode_depths }];
    Ok(SourceCaps { source: src, resolutions, color_modes, bit_depths, max_area_mm, infrared: false, profiles })
}

struct Wia {
    id: String,
}

impl Scanner for Wia {
    fn capabilities(&mut self) -> Result<Capabilities, Error> {
        let _com = Com::init();
        let root = open_device(&self.id)?;
        let mut sources = Vec::new();
        for (src, item) in items(&root)? {
            if sources.iter().any(|s: &SourceCaps| s.source == src) {
                continue;
            }
            sources.push(source_caps(src, &item, &root)?);
        }
        if sources.is_empty() {
            return Err(Error::new(ErrorKind::Protocol, "the scanner reports no flatbed, feeder or film source"));
        }
        Ok(Capabilities { sources })
    }

    fn feeder_loaded(&mut self) -> Option<bool> {
        let _com = Com::init();
        let root = open_device(&self.id).ok()?;
        items(&root).ok()?.iter().any(|(s, _)| *s == Source::Adf).then(|| feeder_status(&root)).flatten()
    }

    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
        self.scan_with_meta(req, cancel, progress).map(|v| v.into_iter().map(|(img, _)| img).collect())
    }

    fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut pages = Vec::new();
        let route = Route { transport: Transport::Wia, address: self.id.clone() };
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
        // Bounded channel(2): delivers completed pages promptly as each COM stream finishes
        // while backpressuring the WIA callback thread if downstream storage falls behind.
        let (tx, rx) = mpsc::sync_channel::<Msg>(2);
        let (id, req2) = (self.id.clone(), req.clone());
        if let Some(prev) = WINDING_DOWN.lock().unwrap().take() {
            let _ = prev.join();
        }
        CANCEL.store(false, Ordering::Relaxed);
        let worker = std::thread::spawn(move || {
            let r = transfer(&id, &req2, tx.clone());
            let _ = tx.send(Msg::Done(r));
        });
        let mut delivered = 0usize;
        let result = loop {
            if cancel.load(Ordering::Relaxed) {
                if !CANCEL.swap(true, Ordering::Relaxed) {
                    if let Some(t) = ACTIVE.lock().unwrap().take() {
                        std::thread::spawn(move || {
                            let t = t;
                            let _com = Com::init();
                            let _ = unsafe { t.0.Cancel() };
                        });
                    }
                }
                *WINDING_DOWN.lock().unwrap() = Some(worker);
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Msg::Status(p)) => progress(Progress::Fraction(p)),
                Ok(Msg::Page(img, meta)) => {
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
                        CANCEL.store(true, Ordering::Relaxed);
                        *WINDING_DOWN.lock().unwrap() = Some(worker);
                        return Err(e);
                    }
                    delivered += 1;
                }
                Ok(Msg::Rows(s)) => progress(Progress::Rows(s)),
                Ok(Msg::Started) => progress(Progress::Started),
                Ok(Msg::Done(r)) => break r,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Error::new(ErrorKind::Protocol, "WIA transfer thread ended")),
            }
        };
        let _ = worker.join();
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
        }
        result?;
        if delivered == 0 {
            return Err(Error::new(ErrorKind::Protocol, "the scanner sent no image"));
        }
        Ok(delivered)
    }
}

/// Set by the scanning thread when the user cancels; the transfer callback answers S_FALSE.
/// One WIA transfer runs at a time, so a single flag is enough.
static CANCEL: AtomicBool = AtomicBool::new(false);
/// A cancelled transfer still finishing in the driver; the next scan joins it first.
static WINDING_DOWN: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
/// The transfer in progress, so a cancel can interrupt it without waiting for a callback.
static ACTIVE: Mutex<Option<SendTransfer>> = Mutex::new(None);

struct SendTransfer(IWiaTransfer);
// SAFETY: created on a multithreaded-apartment thread; MTA interface pointers may be called from
// any MTA thread, and `Cancel` is only ever called from one.
unsafe impl Send for SendTransfer {}

enum Msg {
    Started,
    Status(f32),
    Page(NativeImage, SourceFacts),
    Rows(crate::Strip),
    Done(Result<(), Error>),
}

/// Upper bound on one WIA COM stream (512 MiB) to guard against malformed headers/runaway streams.
const MAX_WIA_STREAM_BYTES: u64 = 512 * 1024 * 1024;
const WIA_TRANSFER_MSG_END_OF_STREAM: u32 = 2;
const WIA_TRANSFER_MSG_END_OF_TRANSFER: u32 = 3;

#[derive(Clone, Copy)]
struct WiaAppliedMeta {
    req_resolution: u32,
    req_bits: u8,
    applied_xres: Option<f32>,
    applied_yres: Option<f32>,
    applied_type: Option<i32>,
    applied_depth: Option<i32>,
}

fn decode_wia_stream(s: &IStream, applied: WiaAppliedMeta) -> Result<(NativeImage, SourceFacts), Error> {
    let bytes = read_all(s)?;
    let (mut img, mut meta) = decode_native(&bytes)?;
    drop(bytes);
    let said = (meta.bits_per_sample, meta.color_model);
    if meta.dpi_provenance == DpiProvenance::Assumed {
        if let (Some(dx), Some(dy)) = (
            applied.applied_xres.and_then(SourceFacts::valid_dpi),
            applied.applied_yres.and_then(SourceFacts::valid_dpi),
        ) {
            meta.dpi_x = dx;
            meta.dpi_y = dy;
            meta.dpi_provenance = DpiProvenance::Confirmed;
        }
    }
    if let (Some(dt), Some(dp)) = (applied.applied_type, applied.applied_depth) {
        let confirmed_bits = match (dt as u32, dp) {
            (WIA_DATA_COLOR, 48) => Some(16),
            (WIA_DATA_COLOR, 24) => Some(8),
            (WIA_DATA_GRAYSCALE, 16) => Some(16),
            (WIA_DATA_GRAYSCALE, 8) => Some(8),
            (WIA_DATA_THRESHOLD, 1) => Some(1),
            _ => None,
        };
        if let Some(b) = confirmed_bits {
            if meta.depth_provenance == DepthProvenance::Assumed {
                meta.bits_per_sample = b;
                meta.depth_provenance = DepthProvenance::Confirmed;
            }
        }
        if dt as u32 == WIA_DATA_GRAYSCALE && meta.color_model == SourceColorModel::Rgb {
            meta.color_model = SourceColorModel::Gray;
        }
    }
    if said != (meta.bits_per_sample, meta.color_model) {
        // The file alone didn't tell what the scanner was set to.
        img = img.fitting(&meta);
    }
    meta.reconcile_request(applied.req_resolution, applied.req_bits, Transport::Wia.label());
    Ok((img, meta))
}

fn transfer(id: &str, req: &ScanRequest, tx: mpsc::SyncSender<Msg>) -> Result<(), Error> {
    let _com = Com::init();
    let root = open_device(id)?;
    let want = if req.source == Source::AdfDuplex { Source::Adf } else { req.source };
    let item = items(&root)?.into_iter().find(|(s, _)| *s == want).map(|(_, i)| i).ok_or_else(|| Error::new(ErrorKind::Rejected, format!("no {} on this scanner", req.source.label())))?;
    let ps = storage(&item)?;
    let (data_type, depth) = match (req.color_mode, req.bit_depth) {
        (ColorMode::Color, 16) => (WIA_DATA_COLOR, 48),
        (ColorMode::Color, _) => (WIA_DATA_COLOR, 24),
        (ColorMode::Gray, 16) => (WIA_DATA_GRAYSCALE, 16),
        (ColorMode::Gray, _) => (WIA_DATA_GRAYSCALE, 8),
        (ColorMode::BlackWhite, _) => (WIA_DATA_THRESHOLD, 1),
    };
    write_i32(&ps, WIA_IPA_DATATYPE, data_type as i32, "data type")?;
    write_i32(&ps, WIA_IPA_DEPTH, depth, "bit depth")?;
    write_i32(&ps, WIA_IPS_XRES, req.resolution as i32, "horizontal resolution")?;
    write_i32(&ps, WIA_IPS_YRES, req.resolution as i32, "vertical resolution")?;
    let applied = WiaAppliedMeta {
        req_resolution: req.resolution,
        req_bits: if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth },
        applied_xres: read_i32(&ps, WIA_IPS_XRES).filter(|&v| v > 0).map(|v| v as f32),
        applied_yres: read_i32(&ps, WIA_IPS_YRES).filter(|&v| v > 0).map(|v| v as f32),
        applied_depth: read_i32(&ps, WIA_IPA_DEPTH),
        applied_type: read_i32(&ps, WIA_IPA_DATATYPE),
    };
    let px = |mm: f32| (mm / 25.4 * req.resolution as f32).floor().max(0.0) as i32;
    let limit = |id: u32| match valid(&ps, id) {
        Valid::Range { min, max, .. } => (min, max),
        _ => (0, i32::MAX),
    };
    let [x, y, w, h] = req.area_mm.unwrap_or([0.0, 0.0, f32::MAX / 4.0, f32::MAX / 4.0]);
    for (id, mm, what) in [(WIA_IPS_XPOS, x, "left edge"), (WIA_IPS_YPOS, y, "top edge")] {
        let (lo, hi) = limit(id);
        write_i32(&ps, id, px(mm).clamp(lo, hi), what)?;
    }
    for (id, mm, what) in [(WIA_IPS_XEXTENT, w, "width"), (WIA_IPS_YEXTENT, h, "height")] {
        let (lo, hi) = limit(id);
        write_i32(&ps, id, px(mm.min(1.0e6)).clamp(lo.max(1), hi), what)?;
    }
    if want == Source::Adf && feeder_status(&root) == Some(false) {
        return Err(Error::new(ErrorKind::NoDocument, EMPTY_FEEDER));
    }
    if want == Source::Adf {
        write_i32(&ps, WIA_IPS_PAGES, ALL_PAGES as i32, "page count")?;
        if req.source == Source::AdfDuplex {
            let sel = read_i32(&ps, WIA_IPS_DOCUMENT_HANDLING_SELECT).unwrap_or(FEEDER as i32);
            write_i32(&ps, WIA_IPS_DOCUMENT_HANDLING_SELECT, (sel & !(FRONT_ONLY as i32)) | DUPLEX as i32, "both sides")?;
        }
    }
    let transfer: IWiaTransfer = item.cast().map_err(|e| err(e, "transfer"))?;
    let current = std::sync::Arc::new(Mutex::new(None::<StreamBox>));
    let emitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_err = std::sync::Arc::new(Mutex::new(None::<Error>));
    let callback: IWiaTransferCallback = Callback {
        tx: Mutex::new(tx.clone()),
        current: current.clone(),
        emitted: emitted.clone(),
        first_err: first_err.clone(),
        applied,
        live: Mutex::new(Live::default()),
    }
    .into();
    let _ = tx.send(Msg::Started);
    *ACTIVE.lock().unwrap() = Some(SendTransfer(transfer.clone()));
    let r = unsafe { transfer.Download(0, &callback) };
    ACTIVE.lock().unwrap().take();
    if CANCEL.load(Ordering::Relaxed) {
        let _ = current.lock().unwrap().take();
        return Ok(());
    }
    if let Some(e) = first_err.lock().unwrap().take() {
        let _ = current.lock().unwrap().take();
        return Err(e);
    }
    // Flush any final stream not already finalized by END_OF_STREAM / END_OF_TRANSFER.
    let leftover = current.lock().unwrap().take();
    let have_pages = emitted.load(Ordering::Relaxed) > 0 || leftover.as_ref().is_some_and(|s| stream_len(&s.0) > 0);
    match r {
        Err(e) if want == Source::Adf && have_pages && e.code().0 as u32 == 0x8021_0003 => {}
        Err(e) if want == Source::Adf && e.code().0 as u32 == 0x8021_0003 => return Err(Error::new(ErrorKind::NoDocument, EMPTY_FEEDER)),
        r => r.map_err(|e| err(e, "scanning"))?,
    }
    if let Some(s) = leftover.filter(|s| stream_len(&s.0) > 0) {
        let (img, meta) = decode_wia_stream(&s.0, applied)?;
        drop(s);
        let _ = tx.send(Msg::Page(img, meta));
    }
    Ok(())
}

/// An `IStream` kept by the callback only while its page is actively transferring.
struct StreamBox(IStream);
unsafe impl Send for StreamBox {}

fn stream_len(s: &IStream) -> u64 {
    let mut n = 0u64;
    let _ = unsafe { s.Seek(0, windows::Win32::System::Com::STREAM_SEEK_END, Some(&mut n)) };
    n
}

fn read_all(s: &IStream) -> Result<Vec<u8>, Error> {
    let total = stream_len(s);
    if total == 0 {
        return Err(Error::new(ErrorKind::Protocol, "WIA delivered an empty page stream"));
    }
    if total > MAX_WIA_STREAM_BYTES {
        return Err(Error::new(ErrorKind::Protocol, format!("WIA stream exceeds {} MiB limit ({total} bytes)", MAX_WIA_STREAM_BYTES >> 20)));
    }
    unsafe { s.Seek(0, STREAM_SEEK_SET, None) }.map_err(|e| err(e, "reading the page"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total as usize)
        .map_err(|_| Error::new(ErrorKind::Protocol, "cannot allocate WIA stream buffer"))?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut n = 0u32;
        let hr = unsafe { s.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n)) };
        if hr.is_err() {
            return Err(err(hr.into(), "reading the page"));
        }
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > MAX_WIA_STREAM_BYTES {
            return Err(Error::new(ErrorKind::Protocol, "WIA stream exceeded size limit while reading"));
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    Ok(out)
}

#[implement(IWiaTransferCallback)]
struct Callback {
    tx: Mutex<mpsc::SyncSender<Msg>>,
    current: std::sync::Arc<Mutex<Option<StreamBox>>>,
    emitted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    first_err: std::sync::Arc<Mutex<Option<Error>>>,
    applied: WiaAppliedMeta,
    live: Mutex<Live>,
}

/// Rows of the current page already sent for the live view.
#[derive(Default)]
struct Live {
    page: usize,
    reader: Option<StreamBox>,
    layout: Option<crate::decode::BmpLayout>,
    done: usize,
    off: bool,
}

impl Callback {
    /// Decodes and emits the currently held COM stream, then releases its `IStream`
    /// immediately so HGLOBAL memory does not accumulate across feeder sheets.
    fn finish_current_stream(&self) {
        let Some(stream) = self.current.lock().unwrap().take() else { return };
        // Drop live preview reader clone so the COM stream's refcount hits zero once decoded.
        *self.live.lock().unwrap() = Live::default();
        if stream_len(&stream.0) == 0 || CANCEL.load(Ordering::Relaxed) {
            return;
        }
        match decode_wia_stream(&stream.0, self.applied) {
            Ok((img, meta)) => {
                drop(stream);
                self.emitted.fetch_add(1, Ordering::Relaxed);
                let _ = self.tx.lock().unwrap().send(Msg::Page(img, meta));
            }
            Err(e) => {
                let mut slot = self.first_err.lock().unwrap();
                if slot.is_none() {
                    *slot = Some(e);
                }
            }
        }
    }

    fn stream_rows(&self) {
        let cur = self.current.lock().unwrap();
        let Some(page) = cur.as_ref() else { return };
        let page_num = self.emitted.load(Ordering::Relaxed) + 1;
        let mut live = self.live.lock().unwrap();
        if live.page != page_num {
            *live = Live { page: page_num, reader: unsafe { page.0.Clone() }.ok().map(StreamBox), ..Live::default() };
        }
        drop(cur);
        if live.off {
            return;
        }
        let Some(reader) = live.reader.as_ref().map(|r| r.0.clone()) else { return };
        let mut size = 0u64;
        if unsafe { reader.Seek(0, windows::Win32::System::Com::STREAM_SEEK_END, Some(&mut size)) }.is_err() {
            return;
        }
        let read = |from: usize, len: usize| -> Option<Vec<u8>> {
            unsafe { reader.Seek(from as i64, STREAM_SEEK_SET, None) }.ok()?;
            let mut buf = vec![0u8; len];
            let mut got = 0usize;
            while got < len {
                let mut n = 0u32;
                unsafe { reader.Read(buf[got..].as_mut_ptr().cast(), (len - got) as u32, Some(&mut n)) }.ok().ok()?;
                if n == 0 {
                    return None;
                }
                got += n as usize;
            }
            Some(buf)
        };
        let size = size as usize;
        if live.layout.is_none() {
            let head = (size).min(64 * 1024);
            let Some(b) = read(0, head) else { return };
            match crate::decode::BmpLayout::parse(&b) {
                Ok(l) if l.offset <= size => live.layout = Some(l),
                Ok(_) => return,
                Err(_) if b.len() >= 64 * 1024 || (b.len() >= 2 && &b[..2] != b"BM") => live.off = true,
                Err(_) => return,
            }
        }
        let Some(l) = &live.layout else { return };
        let avail = (size.saturating_sub(l.offset) / l.stride).min(l.h);
        let first = live.done;
        if avail <= first {
            return;
        }
        let Some(data) = read(l.offset + first * l.stride, (avail - first) * l.stride) else { return };
        let Ok((y, rows)) = l.rows(&data, first, avail - first) else { return };
        let strip = crate::Strip { page: live.page, width: l.w as u32, height: l.h as u32, y: y as u32, rows: std::sync::Arc::new(rows) };
        live.done = avail;
        let _ = self.tx.lock().unwrap().try_send(Msg::Rows(strip));
    }
}

impl IWiaTransferCallback_Impl for Callback_Impl {
    fn TransferCallback(&self, _flags: i32, params: *const WiaTransferParams) -> windows::core::Result<()> {
        if let Some(p) = unsafe { params.as_ref() } {
            match p.lMessage as u32 {
                WIA_TRANSFER_MSG_STATUS => {
                    self.stream_rows();
                    let _ = self.tx.lock().unwrap().try_send(Msg::Status(p.lPercentComplete.clamp(0, 100) as f32 / 100.0));
                }
                WIA_TRANSFER_MSG_END_OF_STREAM | WIA_TRANSFER_MSG_END_OF_TRANSFER => {
                    self.finish_current_stream();
                }
                _ => {}
            }
        }
        if CANCEL.load(Ordering::Relaxed) || self.first_err.lock().unwrap().is_some() {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        Ok(())
    }

    fn GetNextStream(&self, _flags: i32, _name: &BSTR, _full_name: &BSTR) -> windows::core::Result<IStream> {
        // Release any previous page stream before allocating the next COM stream.
        self.finish_current_stream();
        if CANCEL.load(Ordering::Relaxed) || self.first_err.lock().unwrap().is_some() {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        let s = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }?;
        *self.current.lock().unwrap() = Some(StreamBox(s.clone()));
        Ok(s)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_becomes_standard_resolutions() {
        assert_eq!(values(Valid::Range { min: 75, max: 1200, step: 1 }, &STANDARD_DPI), [75, 100, 150, 200, 300, 400, 600, 1200]);
        assert_eq!(values(Valid::List(vec![300, 75, 0, 150]), &STANDARD_DPI), [75, 150, 300]);
    }

    /// Times full-glass scans at preview and scan resolutions (nothing kept or written):
    /// `SHINSCAN_HW_TIMING=1 cargo test -p shinscan-devices -- --nocapture hardware_timing`.
    #[test]
    fn hardware_timing() {
        if std::env::var_os("SHINSCAN_HW_TIMING").is_none() {
            return;
        }
        let b = WiaBackend;
        let found = b.discover(Duration::ZERO);
        let Some(f) = found.first() else { panic!("no WIA scanner") };
        let mut s = b.open(&f.route).unwrap();
        for dpi in [75u32, 150, 300, 75] {
            let req = ScanRequest { source: Source::Flatbed, resolution: dpi, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
            let t = std::time::Instant::now();
            let mut first = None;
            let pages = s.scan(&req, &AtomicBool::new(false), &mut |p| if matches!(p, Progress::Rows(_)) && first.is_none() { first = Some(t.elapsed().as_secs_f64()) }).unwrap();
            eprintln!("{dpi} dpi: {}x{} in {:.1} s (first rows at {:.1} s)", pages[0].width, pages[0].height, t.elapsed().as_secs_f64(), first.unwrap_or(-1.0));
        }
    }

    /// Talks to the real scanner: `SHINSCAN_HW=1 cargo test -p shinscan-devices -- --nocapture hardware`.
    #[test]
    fn hardware_preview() {
        if std::env::var_os("SHINSCAN_HW").is_none() {
            return;
        }
        let b = WiaBackend;
        let found = b.discover(Duration::ZERO);
        eprintln!("WIA scanners: {found:#?}");
        let Some(f) = found.first() else { panic!("no WIA scanner") };
        let mut s = b.open(&f.route).unwrap();
        let caps = s.capabilities().unwrap();
        eprintln!("capabilities: {caps:#?}");
        let sc = &caps.sources[0];
        let req = ScanRequest { source: sc.source, resolution: sc.resolutions[0], color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        let t = std::time::Instant::now();
        let mut events = Vec::new();
        let pages = s.scan(&req, &AtomicBool::new(false), &mut |p| events.push(p)).unwrap();
        eprintln!("scanned {}x{} in {:.1} s, {} progress events", pages[0].width, pages[0].height, t.elapsed().as_secs_f64(), events.len());
        // Nothing is written to disk: the glass may hold private documents.
        let mean = pages[0].to_rgba16().unwrap().data.iter().map(|&v| v as f64).sum::<f64>() / pages[0].to_rgba16().unwrap().data.len() as f64;
        assert!(mean > 0.0, "blank page");
        // The live strips must add up to exactly the delivered page.
        let mut data = Vec::new();
        for e in &events {
            if let Progress::Rows(st) = e {
                assert_eq!(st.y as usize * pages[0].width as usize * 4, data.len(), "strip out of order");
                data.extend_from_slice(&st.rows.data);
            }
        }
        let strips = events.iter().filter(|e| matches!(e, Progress::Rows(_))).count();
        eprintln!("{strips} live strips");
        assert!(strips > 0 && data == pages[0].to_rgba16().unwrap().data, "live strips differ from the page");

        // Cancel a 300 dpi scan while rows are arriving (after the first strip).
        let big = ScanRequest { resolution: 300, ..req.clone() };
        let flag = AtomicBool::new(false);
        let t = std::time::Instant::now();
        let mut first = None;
        let r = s.scan(&big, &flag, &mut |p| if let Progress::Rows(st) = p {
            if first.is_none() {
                first = Some((t.elapsed().as_secs_f64(), st.y + st.rows.height));
                flag.store(true, Ordering::Relaxed);
            }
        });
        let (at, rows) = first.unwrap_or_default();
        eprintln!("cancelled at {at:.1} s ({rows} rows in), returned {:?} after {:.1} s", r.as_ref().map(|p| p.len()).map_err(|e| e.kind.clone()), t.elapsed().as_secs_f64());
        assert_eq!(r.err().map(|e| e.kind), Some(ErrorKind::Cancelled));
        assert!(t.elapsed().as_secs_f64() - at < 0.5, "cancel took too long");

        // Cancel a 300 dpi scan after 1.5 s, then check the scanner still works.
        let big = ScanRequest { resolution: 300, ..req.clone() };
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(1500)); f2.store(true, Ordering::Relaxed) });
        let t = std::time::Instant::now();
        let r = s.scan(&big, &flag, &mut |_| {});
        assert!(t.elapsed() < Duration::from_millis(2000), "cancel took too long");
        eprintln!("cancelled scan returned {:?} after {:.1} s", r.as_ref().map(|p| p.len()).map_err(|e| e.kind.clone()), t.elapsed().as_secs_f64());
        assert_eq!(r.err().map(|e| e.kind), Some(ErrorKind::Cancelled));
        let t = std::time::Instant::now();
        let again = s.scan(&req, &AtomicBool::new(false), &mut |_| {}).unwrap();
        eprintln!("scan after cancel: {}x{} in {:.1} s", again[0].width, again[0].height, t.elapsed().as_secs_f64());
    }

    /// Reads the feeder's properties without feeding paper:
    /// `SHINSCAN_HW_FEEDER=1 cargo test -p shinscan-devices -- --nocapture feeder_probe`.
    #[test]
    fn hardware_feeder_probe() {
        if std::env::var_os("SHINSCAN_HW_FEEDER").is_none() {
            return;
        }
        let _com = Com::init();
        let found = WiaBackend.discover(Duration::ZERO);
        let root = open_device(&found.first().expect("no WIA scanner").route.address).unwrap();
        let rps = storage(&root).unwrap();
        let (_, item) = items(&root).unwrap().into_iter().find(|(s, _)| *s == Source::Adf).expect("no feeder");
        let ps = storage(&item).unwrap();
        write_i32(&ps, WIA_IPS_XRES, 300, "x").unwrap();
        write_i32(&ps, WIA_IPS_YRES, 300, "y").unwrap();
        for (name, id) in [
            ("DOC_HANDLING_CAPS", 3086), ("DOC_HANDLING_STATUS", 3087), ("DOC_HANDLING_SELECT", WIA_IPS_DOCUMENT_HANDLING_SELECT),
            ("PAGES", WIA_IPS_PAGES), ("PAGE_SIZE", WIA_IPS_PAGE_SIZE), ("PAGE_WIDTH", WIA_IPS_PAGE_WIDTH), ("PAGE_HEIGHT", WIA_IPS_PAGE_HEIGHT),
            ("MAX_H", WIA_IPS_MAX_HORIZONTAL_SIZE), ("MAX_V", WIA_IPS_MAX_VERTICAL_SIZE), ("MIN_V", WIA_IPS_MIN_VERTICAL_SIZE),
            ("XEXTENT", WIA_IPS_XEXTENT), ("YEXTENT", WIA_IPS_YEXTENT), ("AUTO_CROP", WIA_IPS_AUTO_CROP), ("BLANK_PAGES", WIA_IPS_BLANK_PAGES),
            ("FEEDER_CONTROL", WIA_IPS_FEEDER_CONTROL), ("SHEET_FEEDER_REG", WIA_IPS_SHEET_FEEDER_REGISTRATION), ("ORIENTATION", 3082), ("ROTATION", 3083),
        ] {
            eprintln!("{name:20} item={:?} {:?}  root={:?} {:?}", read_i32(&ps, id), valid(&ps, id), read_i32(&rps, id), valid(&rps, id));
        }
        // Every property of each source, by id, name and value (vendor ones included).
        for (src, it) in items(&root).unwrap() {
            let ps = storage(&it).unwrap();
            let Ok(en) = (unsafe { ps.Enum() }) else { continue };
            loop {
                let mut st = [windows::Win32::System::Com::StructuredStorage::STATPROPSTG::default()];
                let mut got = 0;
                if unsafe { en.Next(&mut st, Some(&mut got)) }.is_err() || got == 0 {
                    break;
                }
                let name = unsafe { st[0].lpwstrName.to_string() }.unwrap_or_default();
                let id = st[0].propid;
                eprintln!("PROP {src:?} {id} {name:?} = {:?} / {:?} {:?}", read_i32(&ps, id), read_str(&ps, id), valid(&ps, id));
            }
        }
        for (src, it) in items(&root).unwrap() {
            let ps = storage(&it).unwrap();
            for (name, id) in [("BRIGHTNESS", WIA_IPS_BRIGHTNESS), ("CONTRAST", WIA_IPS_CONTRAST), ("THRESHOLD", 6159), ("DATATYPE", WIA_IPA_DATATYPE), ("DEPTH", WIA_IPA_DEPTH)] {
                eprintln!("{src:?} {name:12} {:?} {:?}", read_i32(&ps, id), valid(&ps, id));
            }
        }
    }
}
