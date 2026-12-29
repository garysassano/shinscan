//! Linux SANE backend loaded dynamically at runtime via `dlopen("libsane.so.1")`.
//!
//! Zero compile-time `libsane-dev` header or link-time dependency; if SANE is not installed on
//! the host, discovery returns cleanly with zero devices while eSCL/IPP-over-USB remain active.
//! Pure parsing and frame-decoding helpers live outside `#[cfg(target_os = "linux")]` so they are
//! unit-tested on every target OS.

use shinscan_image::{Image16, NativeImage, SourceColorModel, SourceFacts};

use crate::{ColorMode, Error, ErrorKind, Source};

/// Maps common SANE `source` option strings across Epson/Canon/HP/Brother/Fujitsu/Kodak backends.
pub fn parse_sane_source(raw: &str) -> Option<Source> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("duplex") || lower.contains("both") {
        Some(Source::AdfDuplex)
    } else if lower.contains("adf") || lower.contains("feeder") || lower.contains("front") {
        Some(Source::Adf)
    } else if lower.contains("transparency") || lower.contains("film") || lower.contains("slide") || lower.contains("tpu") {
        Some(Source::Film)
    } else if lower.contains("flatbed") || lower.contains("platen") || lower.contains("normal") {
        Some(Source::Flatbed)
    } else {
        None
    }
}

/// Maps common SANE `mode` option strings to [`ColorMode`].
pub fn parse_sane_color_mode(raw: &str) -> Option<ColorMode> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("color") || lower.contains("colour") || lower == "rgb" {
        Some(ColorMode::Color)
    } else if lower.contains("gray") || lower.contains("grey") {
        Some(ColorMode::Gray)
    } else if lower.contains("lineart") || lower.contains("halftone") || lower.contains("binary") || lower.contains("mono") || lower.contains("black") {
        Some(ColorMode::BlackWhite)
    } else {
        None
    }
}

/// Decodes a raw SANE frame (`SANE_FRAME_RGB = 1` or `SANE_FRAME_GRAY = 0`, 1/8/16-bit depth)
/// into a compacted [`NativeImage`] + [`SourceFacts`].
pub fn decode_sane_frame(
    is_rgb: bool,
    depth: u8,
    width: u32,
    height: u32,
    bytes_per_line: usize,
    raw: &[u8],
    dpi: u32,
) -> Result<(NativeImage, SourceFacts), Error> {
    if width == 0 || height == 0 {
        return Err(Error::new(ErrorKind::Protocol, "SANE returned empty image"));
    }
    let need_bytes = bytes_per_line.saturating_mul(height as usize);
    if raw.len() < need_bytes {
        return Err(Error::new(ErrorKind::Protocol, format!("SANE frame truncated: got {} of {need_bytes} bytes", raw.len())));
    }
    let mut data = vec![u16::MAX; width as usize * height as usize * 4];
    match (is_rgb, depth) {
        (true, 8) => {
            for y in 0..height as usize {
                let src = &raw[y * bytes_per_line..];
                for x in 0..width as usize {
                    let o = (y * width as usize + x) * 4;
                    data[o] = u16::from(src[x * 3]) * 257;
                    data[o + 1] = u16::from(src[x * 3 + 1]) * 257;
                    data[o + 2] = u16::from(src[x * 3 + 2]) * 257;
                }
            }
            let facts = SourceFacts::confirmed(dpi as f32, 8, SourceColorModel::Rgb, "SANE");
            Ok((NativeImage::from_rgba16_with_facts(&Image16 { width, height, data, srgb: true }, &facts), facts))
        }
        (true, 16) => {
            for y in 0..height as usize {
                let src = &raw[y * bytes_per_line..];
                for x in 0..width as usize {
                    let o = (y * width as usize + x) * 4;
                    let b = x * 6;
                    data[o] = u16::from_ne_bytes([src[b], src[b + 1]]);
                    data[o + 1] = u16::from_ne_bytes([src[b + 2], src[b + 3]]);
                    data[o + 2] = u16::from_ne_bytes([src[b + 4], src[b + 5]]);
                }
            }
            let facts = SourceFacts::confirmed(dpi as f32, 16, SourceColorModel::Rgb, "SANE");
            Ok((NativeImage::from_rgba16_with_facts(&Image16 { width, height, data, srgb: true }, &facts), facts))
        }
        (false, 8) => {
            for y in 0..height as usize {
                let src = &raw[y * bytes_per_line..];
                for x in 0..width as usize {
                    let v = u16::from(src[x]) * 257;
                    let o = (y * width as usize + x) * 4;
                    data[o] = v;
                    data[o + 1] = v;
                    data[o + 2] = v;
                }
            }
            let facts = SourceFacts::confirmed(dpi as f32, 8, SourceColorModel::Gray, "SANE");
            Ok((NativeImage::from_rgba16_with_facts(&Image16 { width, height, data, srgb: true }, &facts), facts))
        }
        (false, 16) => {
            for y in 0..height as usize {
                let src = &raw[y * bytes_per_line..];
                for x in 0..width as usize {
                    let b = x * 2;
                    let v = u16::from_ne_bytes([src[b], src[b + 1]]);
                    let o = (y * width as usize + x) * 4;
                    data[o] = v;
                    data[o + 1] = v;
                    data[o + 2] = v;
                }
            }
            let facts = SourceFacts::confirmed(dpi as f32, 16, SourceColorModel::Gray, "SANE");
            Ok((NativeImage::from_rgba16_with_facts(&Image16 { width, height, data, srgb: true }, &facts), facts))
        }
        (false, 1) => {
            // SANE 1-bit Lineart: bit=1 is black ink, bit=0 is white paper (MSB first).
            for y in 0..height as usize {
                let src = &raw[y * bytes_per_line..];
                for x in 0..width as usize {
                    let bit = (src[x >> 3] >> (7 - (x & 7))) & 1;
                    let v = if bit != 0 { 0u16 } else { u16::MAX };
                    let o = (y * width as usize + x) * 4;
                    data[o] = v;
                    data[o + 1] = v;
                    data[o + 2] = v;
                }
            }
            let facts = SourceFacts::confirmed(dpi as f32, 1, SourceColorModel::BlackWhite, "SANE");
            Ok((NativeImage::from_rgba16_with_facts(&Image16 { width, height, data, srgb: true }, &facts), facts))
        }
        _ => Err(Error::new(ErrorKind::Protocol, format!("unsupported SANE frame (rgb={is_rgb}, depth={depth})"))),
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    #![allow(unsafe_code, dead_code)]

    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::mem::transmute_copy;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use crate::{Backend, Capabilities, ColorMode, Error, ErrorKind, Found, NativeImage, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceFacts, Transport};

    use super::{decode_sane_frame, parse_sane_color_mode, parse_sane_source};

    const SANE_STATUS_GOOD: c_int = 0;
    const SANE_STATUS_CANCELLED: c_int = 2;
    const SANE_STATUS_DEVICE_BUSY: c_int = 3;
    const SANE_STATUS_EOF: c_int = 5;
    const SANE_STATUS_NO_DOCS: c_int = 7;

    const SANE_TYPE_INT: c_int = 1;
    const SANE_TYPE_FIXED: c_int = 2;
    const SANE_TYPE_STRING: c_int = 3;

    const SANE_CONSTRAINT_RANGE: c_int = 1;
    const SANE_CONSTRAINT_WORD_LIST: c_int = 2;
    const SANE_CONSTRAINT_STRING_LIST: c_int = 3;

    const SANE_ACTION_GET_VALUE: c_int = 0;
    const SANE_ACTION_SET_VALUE: c_int = 1;

    const SANE_FRAME_GRAY: c_int = 0;
    const SANE_FRAME_RGB: c_int = 1;

    #[repr(C)]
    struct SaneDevice {
        name: *const c_char,
        vendor: *const c_char,
        model: *const c_char,
        kind: *const c_char,
    }

    #[repr(C)]
    struct SaneRange {
        min: i32,
        max: i32,
        quant: i32,
    }

    #[repr(C)]
    union SaneConstraint {
        string_list: *const *const c_char,
        word_list: *const i32,
        range: *const SaneRange,
    }

    #[repr(C)]
    struct SaneOptionDescriptor {
        name: *const c_char,
        title: *const c_char,
        desc: *const c_char,
        kind: c_int,
        unit: c_int,
        size: c_int,
        cap: c_int,
        constraint_type: c_int,
        constraint: SaneConstraint,
    }

    #[repr(C)]
    #[derive(Default)]
    struct SaneParameters {
        format: c_int,
        last_frame: c_int,
        bytes_per_line: c_int,
        pixels_per_line: c_int,
        lines: c_int,
        depth: c_int,
    }

    struct SaneApi {
        init: unsafe extern "C" fn(*mut c_int, *const c_void) -> c_int,
        exit: unsafe extern "C" fn(),
        get_devices: unsafe extern "C" fn(*mut *const *const SaneDevice, c_int) -> c_int,
        open: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int,
        close: unsafe extern "C" fn(*mut c_void),
        get_option_descriptor: unsafe extern "C" fn(*mut c_void, c_int) -> *const SaneOptionDescriptor,
        control_option: unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_void, *mut c_int) -> c_int,
        get_parameters: unsafe extern "C" fn(*mut c_void, *mut SaneParameters) -> c_int,
        start: unsafe extern "C" fn(*mut c_void) -> c_int,
        read: unsafe extern "C" fn(*mut c_void, *mut u8, c_int, *mut c_int) -> c_int,
        cancel: unsafe extern "C" fn(*mut c_void),
        strstatus: unsafe extern "C" fn(c_int) -> *const c_char,
    }

    unsafe impl Send for SaneApi {}
    unsafe impl Sync for SaneApi {}

    static SANE: OnceLock<Option<SaneApi>> = OnceLock::new();
    /// SANE's global C library state is not thread-safe for concurrent `get_devices`/`open`.
    static SANE_LOCK: Mutex<()> = Mutex::new(());

    fn load_sane() -> Option<&'static SaneApi> {
        SANE.get_or_init(|| unsafe {
            let mut lib = ptr::null_mut();
            for name in [c"libsane.so.1", c"libsane.so"] {
                lib = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !lib.is_null() {
                    break;
                }
            }
            if lib.is_null() {
                return None;
            }
            unsafe fn sym<T: Copy>(lib: *mut c_void, name: &CStr) -> Option<T> {
                let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
                if p.is_null() {
                    None
                } else {
                    Some(unsafe { transmute_copy::<*mut c_void, T>(&p) })
                }
            }
            let api = SaneApi {
                init: sym(lib, c"sane_init")?,
                exit: sym(lib, c"sane_exit")?,
                get_devices: sym(lib, c"sane_get_devices")?,
                open: sym(lib, c"sane_open")?,
                close: sym(lib, c"sane_close")?,
                get_option_descriptor: sym(lib, c"sane_get_option_descriptor")?,
                control_option: sym(lib, c"sane_control_option")?,
                get_parameters: sym(lib, c"sane_get_parameters")?,
                start: sym(lib, c"sane_start")?,
                read: sym(lib, c"sane_read")?,
                cancel: sym(lib, c"sane_cancel")?,
                strstatus: sym(lib, c"sane_strstatus")?,
            };
            let mut ver = 0;
            if (api.init)(&raw mut ver, ptr::null()) != SANE_STATUS_GOOD {
                return None;
            }
            Some(api)
        })
        .as_ref()
    }

    fn sane_err(api: &SaneApi, status: c_int, what: &str) -> Error {
        let msg = unsafe {
            let p = (api.strstatus)(status);
            if p.is_null() { "unknown SANE error".to_owned() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        };
        let kind = match status {
            SANE_STATUS_CANCELLED => ErrorKind::Cancelled,
            SANE_STATUS_DEVICE_BUSY => ErrorKind::Busy,
            SANE_STATUS_NO_DOCS => ErrorKind::NoDocument,
            _ => ErrorKind::Protocol,
        };
        Error::new(kind, format!("{what}: {msg}"))
    }

    fn cstr(p: *const c_char) -> String {
        if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() } }
    }

    pub struct SaneBackend;

    impl Backend for SaneBackend {
        fn transport(&self) -> Transport {
            Transport::Sane
        }

        fn discover(&self, _timeout: Duration) -> Vec<Found> {
            let Some(api) = load_sane() else { return Vec::new() };
            let _guard = SANE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut list: *const *const SaneDevice = ptr::null();
            if unsafe { (api.get_devices)(&raw mut list, 0) } != SANE_STATUS_GOOD || list.is_null() {
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut i = 0isize;
            loop {
                let dev_ptr = unsafe { *list.offset(i) };
                if dev_ptr.is_null() {
                    break;
                }
                i += 1;
                let dev = unsafe { &*dev_ptr };
                let name = cstr(dev.name);
                if name.is_empty() || name.starts_with("escl:") || name.starts_with("airscan:") {
                    // Prefer ShinScan's native eSCL/IPP-over-USB routes over SANE eSCL wrappers.
                    continue;
                }
                let make = cstr(dev.vendor);
                let model = cstr(dev.model);
                out.push(Found {
                    identity: format!("sane:{name}"),
                    make,
                    model: if model.is_empty() { name.clone() } else { model },
                    route: Route { transport: Transport::Sane, address: name },
                });
            }
            out
        }

        fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
            let api = load_sane().ok_or_else(|| Error::new(ErrorKind::Unreachable, "libsane.so.1 not installed"))?;
            let _guard = SANE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let c_name = CString::new(route.address.as_str()).map_err(|_| Error::new(ErrorKind::Rejected, "invalid SANE device name"))?;
            let mut handle = ptr::null_mut();
            let rc = unsafe { (api.open)(c_name.as_ptr(), &raw mut handle) };
            if rc != SANE_STATUS_GOOD || handle.is_null() {
                return Err(sane_err(api, rc, "sane_open"));
            }
            Ok(Box::new(SaneScanner { api, handle }))
        }
    }

    struct SaneScanner {
        api: &'static SaneApi,
        handle: *mut c_void,
    }

    unsafe impl Send for SaneScanner {}

    impl Drop for SaneScanner {
        fn drop(&mut self) {
            let _guard = SANE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            unsafe { (self.api.close)(self.handle) };
        }
    }

    impl SaneScanner {
        fn find_option(&self, want: &str) -> Option<(c_int, *const SaneOptionDescriptor)> {
            let mut count: i32 = 0;
            let rc = unsafe { (self.api.control_option)(self.handle, 0, SANE_ACTION_GET_VALUE, (&raw mut count).cast(), ptr::null_mut()) };
            if rc != SANE_STATUS_GOOD || count <= 0 {
                return None;
            }
            for idx in 1..count {
                let d = unsafe { (self.api.get_option_descriptor)(self.handle, idx) };
                if d.is_null() {
                    continue;
                }
                let name = unsafe { cstr((*d).name) };
                if name == want {
                    return Some((idx, d));
                }
            }
            None
        }

        unsafe fn string_list(d: *const SaneOptionDescriptor) -> Vec<String> {
            if unsafe { (*d).constraint_type } != SANE_CONSTRAINT_STRING_LIST {
                return Vec::new();
            }
            let list = unsafe { (*d).constraint.string_list };
            if list.is_null() {
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut i = 0isize;
            loop {
                let p = unsafe { *list.offset(i) };
                if p.is_null() {
                    break;
                }
                out.push(cstr(p));
                i += 1;
            }
            out
        }

        fn set_string_option(&self, name: &str, value: &str) {
            if let Some((idx, d)) = self.find_option(name) {
                let size = unsafe { (*d).size }.max(1) as usize;
                let mut buf = vec![0u8; size];
                let bytes = value.as_bytes();
                let n = bytes.len().min(size.saturating_sub(1));
                buf[..n].copy_from_slice(&bytes[..n]);
                unsafe {
                    let _ = (self.api.control_option)(self.handle, idx, SANE_ACTION_SET_VALUE, buf.as_mut_ptr().cast(), ptr::null_mut());
                }
            }
        }

        fn set_int_option(&self, name: &str, value: i32) {
            if let Some((idx, d)) = self.find_option(name) {
                let kind = unsafe { (*d).kind };
                let mut v = if kind == SANE_TYPE_FIXED { value << 16 } else { value };
                unsafe {
                    let _ = (self.api.control_option)(self.handle, idx, SANE_ACTION_SET_VALUE, (&raw mut v).cast(), ptr::null_mut());
                }
            }
        }
    }

    impl Scanner for SaneScanner {
        fn capabilities(&mut self) -> Result<Capabilities, Error> {
            let _guard = SANE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut sources_found = Vec::new();
            if let Some((_, d)) = self.find_option("source") {
                for raw in unsafe { Self::string_list(d) } {
                    if let Some(src) = parse_sane_source(&raw) {
                        if !sources_found.contains(&src) {
                            sources_found.push(src);
                        }
                    }
                }
            }
            if sources_found.is_empty() {
                sources_found.push(Source::Flatbed);
            }

            let mut modes = Vec::new();
            if let Some((_, d)) = self.find_option("mode") {
                for raw in unsafe { Self::string_list(d) } {
                    if let Some(cm) = parse_sane_color_mode(&raw) {
                        if !modes.contains(&cm) {
                            modes.push(cm);
                        }
                    }
                }
            }
            if modes.is_empty() {
                modes = vec![ColorMode::Color, ColorMode::Gray];
            }

            let mut resolutions = Vec::new();
            if let Some((_, d)) = self.find_option("resolution") {
                let ct = unsafe { (*d).constraint_type };
                let kind = unsafe { (*d).kind };
                let to_dpi = |w: i32| if kind == SANE_TYPE_FIXED { (w >> 16).max(1) as u32 } else { w.max(1) as u32 };
                if ct == SANE_CONSTRAINT_WORD_LIST {
                    let wl = unsafe { (*d).constraint.word_list };
                    if !wl.is_null() {
                        let count = unsafe { *wl };
                        for i in 1..=count {
                            resolutions.push(to_dpi(unsafe { *wl.offset(i as isize) }));
                        }
                    }
                } else if ct == SANE_CONSTRAINT_RANGE {
                    let r = unsafe { (*d).constraint.range };
                    if !r.is_null() {
                        let (lo, hi) = unsafe { (to_dpi((*r).min), to_dpi((*r).max)) };
                        for std_dpi in [75, 100, 150, 200, 300, 400, 600, 1200, 2400] {
                            if std_dpi >= lo && std_dpi <= hi {
                                resolutions.push(std_dpi);
                            }
                        }
                    }
                }
            }
            if resolutions.is_empty() {
                resolutions = vec![150, 300, 600];
            }
            resolutions.sort();
            resolutions.dedup();

            let mut bit_depths = vec![8u8];
            if let Some((_, d)) = self.find_option("depth") {
                if unsafe { (*d).constraint_type } == SANE_CONSTRAINT_WORD_LIST {
                    let wl = unsafe { (*d).constraint.word_list };
                    if !wl.is_null() {
                        let count = unsafe { *wl };
                        for i in 1..=count {
                            let b = unsafe { *wl.offset(i as isize) } as u8;
                            if matches!(b, 8 | 16) && !bit_depths.contains(&b) {
                                bit_depths.push(b);
                            }
                        }
                    }
                }
            }
            bit_depths.sort();

            let caps = sources_found
                .into_iter()
                .map(|source| SourceCaps {
                    source,
                    resolutions: resolutions.clone(),
                    color_modes: modes.clone(),
                    bit_depths: bit_depths.clone(),
                    max_area_mm: (215.9, 297.0),
                    infrared: false,
                    profiles: Vec::new(),
                })
                .collect();
            Ok(Capabilities { sources: caps })
        }

        fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
            self.scan_with_meta(req, cancel, progress).map(|v| v.into_iter().map(|(i, _)| i).collect())
        }

        fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
            let _guard = SANE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, d)) = self.find_option("source") {
                let choices = unsafe { Self::string_list(d) };
                if let Some(chosen) = choices.into_iter().find(|s| parse_sane_source(s) == Some(req.source)) {
                    self.set_string_option("source", &chosen);
                }
            }
            if let Some((_, d)) = self.find_option("mode") {
                let choices = unsafe { Self::string_list(d) };
                if let Some(chosen) = choices.into_iter().find(|m| parse_sane_color_mode(m) == Some(req.color_mode)) {
                    self.set_string_option("mode", &chosen);
                }
            }
            self.set_int_option("resolution", req.resolution as i32);
            self.set_int_option("depth", if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth as i32 });

            let mut pages = Vec::new();
            progress(Progress::Started);
            loop {
                if cancel.load(Ordering::Relaxed) {
                    unsafe { (self.api.cancel)(self.handle) };
                    return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
                }
                let rc = unsafe { (self.api.start)(self.handle) };
                if rc == SANE_STATUS_NO_DOCS {
                    if pages.is_empty() {
                        return Err(Error::new(ErrorKind::NoDocument, "the feeder is empty"));
                    }
                    break;
                }
                if rc != SANE_STATUS_GOOD {
                    return Err(sane_err(self.api, rc, "sane_start"));
                }
                let mut params = SaneParameters::default();
                let prc = unsafe { (self.api.get_parameters)(self.handle, &raw mut params) };
                if prc != SANE_STATUS_GOOD {
                    return Err(sane_err(self.api, prc, "sane_get_parameters"));
                }
                let mut raw = Vec::new();
                let mut chunk = vec![0u8; 64 * 1024];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        unsafe { (self.api.cancel)(self.handle) };
                        return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
                    }
                    let mut n: c_int = 0;
                    let rrc = unsafe { (self.api.read)(self.handle, chunk.as_mut_ptr(), chunk.len() as c_int, &raw mut n) };
                    if n > 0 {
                        raw.extend_from_slice(&chunk[..n as usize]);
                    }
                    if rrc == SANE_STATUS_EOF {
                        break;
                    }
                    if rrc != SANE_STATUS_GOOD {
                        return Err(sane_err(self.api, rrc, "sane_read"));
                    }
                }
                let bpl = params.bytes_per_line.max(1) as usize;
                let width = params.pixels_per_line.max(0) as u32;
                let height = if params.lines > 0 { params.lines as u32 } else { (raw.len() / bpl) as u32 };
                let is_rgb = params.format == SANE_FRAME_RGB;
                let (img, facts) = decode_sane_frame(is_rgb, params.depth as u8, width, height, bpl, &raw, req.resolution)?;
                pages.push((img, facts));
                progress(Progress::Page(pages.len()));
                if matches!(req.source, Source::Flatbed | Source::Film) {
                    break;
                }
            }
            Ok(pages)
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::SaneBackend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_sane_sources_and_color_modes() {
        assert_eq!(parse_sane_source("Flatbed"), Some(Source::Flatbed));
        assert_eq!(parse_sane_source("ADF Front"), Some(Source::Adf));
        assert_eq!(parse_sane_source("ADF Duplex"), Some(Source::AdfDuplex));
        assert_eq!(parse_sane_source("Transparency Unit"), Some(Source::Film));
        assert_eq!(parse_sane_color_mode("Color"), Some(ColorMode::Color));
        assert_eq!(parse_sane_color_mode("Gray"), Some(ColorMode::Gray));
        assert_eq!(parse_sane_color_mode("Lineart"), Some(ColorMode::BlackWhite));
    }

    #[test]
    fn decodes_sane_rgb8_gray16_and_bw1_frames() {
        let rgb_raw = vec![255, 0, 128, 10, 20, 30];
        let (img, facts) = decode_sane_frame(true, 8, 2, 1, 6, &rgb_raw, 300).unwrap();
        assert_eq!(img.size(), (2, 1));
        assert_eq!(facts.dpi_x, 300.0);
        assert_eq!(img.pixel_rgba16(0, 0)[0], 65535);
        assert_eq!(img.pixel_rgba16(0, 0)[1], 0);

        // 1-bit MSB-first: 0b1010_0000 -> pixels [black, white, black, white]
        let (bw, bw_facts) = decode_sane_frame(false, 1, 4, 1, 1, &[0b1010_0000], 600).unwrap();
        assert_eq!(bw_facts.bits_per_sample, 1);
        assert_eq!(bw.pixel_rgba16(0, 0)[0], 0);
        assert_eq!(bw.pixel_rgba16(1, 0)[0], 65535);
        assert_eq!(bw.pixel_rgba16(2, 0)[0], 0);
    }
}
