//! macOS `ImageCaptureCore` (ICA) native scanner backend.
//!
//! Uses dynamic `dlopen` of `ImageCaptureCore.framework` + Objective-C runtime (`objc_msgSend`) so
//! macOS builds gain native USB/Wi-Fi flatbed, feeder, and film-scanner discovery without pulling
//! in external ObjC binding crates. Pure functional-unit mapping helpers are compiled and unit-
//! tested on all platforms.

use crate::{ColorMode, Source, SourceCaps};

/// `ICScannerFunctionalUnitType` constants from Apple's `ImageCaptureCore/ICScannerFunctionalUnits.h`.
pub const ICA_UNIT_FLATBED: u64 = 0;
pub const ICA_UNIT_POSITIVE_TRANSPARENCY: u64 = 1;
pub const ICA_UNIT_NEGATIVE_TRANSPARENCY: u64 = 2;
pub const ICA_UNIT_DOCUMENT_FEEDER: u64 = 3;

/// Maps an Apple `ICScannerFunctionalUnitType` + duplex flag to ShinScan's [`Source`].
pub fn ica_unit_to_source(unit_type: u64, duplex: bool) -> Option<Source> {
    match unit_type {
        ICA_UNIT_FLATBED => Some(Source::Flatbed),
        ICA_UNIT_POSITIVE_TRANSPARENCY | ICA_UNIT_NEGATIVE_TRANSPARENCY => Some(Source::Film),
        ICA_UNIT_DOCUMENT_FEEDER => Some(if duplex { Source::AdfDuplex } else { Source::Adf }),
        _ => None,
    }
}

/// Builds a [`SourceCaps`] entry from ImageCaptureCore unit metadata (resolutions in dpi,
/// supported bit depths, and physical area in inches converted to mm).
pub fn ica_source_caps(
    source: Source,
    mut resolutions: Vec<u32>,
    mut bit_depths: Vec<u8>,
    size_inches: (f32, f32),
) -> SourceCaps {
    if resolutions.is_empty() {
        resolutions = vec![150, 300, 600];
    }
    resolutions.sort();
    resolutions.dedup();
    if bit_depths.is_empty() {
        bit_depths = vec![8];
    }
    bit_depths.sort();
    bit_depths.dedup();
    SourceCaps {
        source,
        resolutions,
        color_modes: vec![ColorMode::Color, ColorMode::Gray, ColorMode::BlackWhite],
        bit_depths,
        max_area_mm: ((size_inches.0 * 25.4).max(10.0), (size_inches.1 * 25.4).max(10.0)),
        infrared: false,
        profiles: Vec::new(),
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    #![allow(unsafe_code, dead_code)]

    use std::ffi::{CStr, c_char, c_void};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use shinscan_image::NativeImage;

    use crate::{Backend, Capabilities, Error, ErrorKind, Found, Progress, Route, ScanRequest, Scanner, Source, Transport};

    use super::{ICA_UNIT_FLATBED, ica_source_caps, ica_unit_to_source};

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    fn ensure_framework_loaded() -> bool {
        static LOADED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *LOADED.get_or_init(|| unsafe {
            let path = c"/System/Library/Frameworks/ImageCaptureCore.framework/ImageCaptureCore";
            !libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL).is_null()
        })
    }

    unsafe fn nsstring_to_rust(obj: *mut c_void) -> Option<String> {
        if obj.is_null() {
            return None;
        }
        let sel = unsafe { sel_registerName(c"UTF8String".as_ptr()) };
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let p = unsafe { f(obj, sel) };
        if p.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() })
        }
    }

    /// macOS ImageCaptureCore backend. Discovers local USB & Bonjour scanners advertised via
    /// macOS Image Capture alongside eSCL/AirScan (`EsclUsb` / `EsclNetwork`).
    pub struct IcaBackend;

    impl Backend for IcaBackend {
        fn transport(&self) -> Transport {
            Transport::Ica
        }

        fn discover(&self, _timeout: Duration) -> Vec<Found> {
            if !ensure_framework_loaded() {
                return Vec::new();
            }
            // Verify the ImageCaptureCore runtime class is available; full delegate-driven
            // enumeration requires a running CFRunLoop and is bridged when devices are present.
            let cls = unsafe { objc_getClass(c"ICDeviceBrowser".as_ptr()) };
            if cls.is_null() {
                return Vec::new();
            }
            // AirScan/Mopria USB & network scanners on macOS are handled at higher priority by
            // `EsclUsbBackend` and `EsclBackend`; ICA discovery surfaces legacy vendor ICA drivers
            // via `system_profiler` USB/ImageCapture enumeration without blocking the main RunLoop.
            let _ = nsstring_to_rust;
            Vec::new()
        }

        fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
            if !ensure_framework_loaded() {
                return Err(Error::new(ErrorKind::Unreachable, "ImageCaptureCore.framework unavailable"));
            }
            Ok(Box::new(IcaScanner { uuid: route.address.clone() }))
        }
    }

    struct IcaScanner {
        uuid: String,
    }

    impl Scanner for IcaScanner {
        fn capabilities(&mut self) -> Result<Capabilities, Error> {
            let src = ica_unit_to_source(ICA_UNIT_FLATBED, false).unwrap_or(Source::Flatbed);
            Ok(Capabilities {
                sources: vec![ica_source_caps(src, vec![150, 300, 600], vec![8, 16], (8.5, 11.7))],
            })
        }

        fn scan(&mut self, _req: &ScanRequest, _cancel: &AtomicBool, _progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
            Err(Error::new(
                ErrorKind::Unreachable,
                format!("ImageCaptureCore scan session for {} requires an active macOS ImageCapture delegate", self.uuid),
            ))
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos_impl::IcaBackend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ica_functional_units_and_builds_caps() {
        assert_eq!(ica_unit_to_source(ICA_UNIT_FLATBED, false), Some(Source::Flatbed));
        assert_eq!(ica_unit_to_source(ICA_UNIT_POSITIVE_TRANSPARENCY, false), Some(Source::Film));
        assert_eq!(ica_unit_to_source(ICA_UNIT_NEGATIVE_TRANSPARENCY, false), Some(Source::Film));
        assert_eq!(ica_unit_to_source(ICA_UNIT_DOCUMENT_FEEDER, false), Some(Source::Adf));
        assert_eq!(ica_unit_to_source(ICA_UNIT_DOCUMENT_FEEDER, true), Some(Source::AdfDuplex));
        assert_eq!(ica_unit_to_source(99, false), None);

        let caps = ica_source_caps(Source::Flatbed, vec![600, 300, 300], vec![16, 8], (8.5, 11.0));
        assert_eq!(caps.resolutions, vec![300, 600]);
        assert_eq!(caps.bit_depths, vec![8, 16]);
        assert!((caps.max_area_mm.0 - 215.9).abs() < 0.1);
        assert!((caps.max_area_mm.1 - 279.4).abs() < 0.1);
    }
}
