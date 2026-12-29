//! Print settings, page-range parsing, GDI layout geometry, and Windows direct printer
//! dispatch (`winspool.drv` + `gdi32.dll`) powering ShinScan's in-app Print Preview dialog.
//!
//! Pure geometry, page-range parsing, and RGBA→BGRX conversion compile and run in unit tests on
//! every platform. On Windows, printers are enumerated via `EnumPrintersW` / `GetDefaultPrinterW`
//! and raster pages print directly through `CreateDCW` + `StartDocW` + `StretchDIBits` without
//! invoking the legacy Win32 `PrintDlgW` dialog (whose Windows 11 wrapper displays "This app
//! doesn't support print preview"). Users can still open the printer driver's native
//! `DocumentPropertiesW` sheet or the OS system print dialog on demand.

use std::sync::atomic::AtomicBool;

/// One installed OS printer discovered for the Print Preview destination list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterInfo {
    pub name: String,
    pub port: String,
    pub driver: String,
    pub is_default: bool,
    pub supports_duplex: bool,
    pub offline: bool,
}

/// Output color choice in the Print Preview dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintColor {
    #[default]
    Color,
    Grayscale,
}

/// Page orientation override in the Print Preview dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

/// How each page maps onto the physical paper sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintScale {
    /// Scales cleanly into the printer's printable area preserving aspect ratio.
    #[default]
    Fit,
    /// Prints at exact 1:1 physical millimetres centered on the paper sheet (for ID cards, forms,
    /// and documents that must stay true-to-size; falls back to Fit if larger than the paper).
    ActualSize,
}

/// Two-sided printing mode (offered when the selected printer supports duplex).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintDuplex {
    #[default]
    Off,
    LongEdge,
    ShortEdge,
}

/// Complete specification for a direct print job dispatched from the Print Preview dialog.
#[derive(Clone, Debug)]
pub struct DirectPrintSpec {
    pub printer_name: String,
    pub job_name: String,
    pub paper: rune::PaperSize,
    pub orientation: rune::PageOrientation,
    pub color: PrintColor,
    pub scale: PrintScale,
    pub duplex: PrintDuplex,
    pub copies: u32,
    pub devmode_override: Option<Vec<u8>>,
}

/// One rasterized, color-developed, redacted print page together with its physical extent in mm.
pub struct PreparedPrintPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub phys_mm: (f32, f32),
}

/// Printer device capabilities queried from a GDI `HDC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdiCaps {
    pub physical_w: i32,
    pub physical_h: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub printable_w: i32,
    pub printable_h: i32,
    pub dpi_x: i32,
    pub dpi_y: i32,
}

/// Parses a human page-range expression such as `"1-3, 5"` into sorted, deduplicated 0-based
/// page indices within `0..total`.
pub fn parse_page_range(spec: &str, total: usize) -> Result<Vec<usize>, String> {
    if total == 0 {
        return Err("No pages to print.".into());
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(format!("Enter pages between 1 and {total} (for example 1-{total})."));
    }
    let mut chosen = vec![false; total];
    let mut any = false;
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err("Remove the extra comma in the page range.".into());
        }
        if let Some((a, b)) = token.split_once('-') {
            let start = parse_one_page(a.trim(), total)?;
            let end = parse_one_page(b.trim(), total)?;
            if start > end {
                return Err(format!("Range {start}-{end} is backwards."));
            }
            for p in start..=end {
                chosen[p - 1] = true;
                any = true;
            }
        } else {
            let p = parse_one_page(token, total)?;
            chosen[p - 1] = true;
            any = true;
        }
    }
    if !any {
        return Err(format!("Enter pages between 1 and {total}."));
    }
    Ok(chosen
        .into_iter()
        .enumerate()
        .filter_map(|(idx, on)| on.then_some(idx))
        .collect())
}

fn parse_one_page(s: &str, total: usize) -> Result<usize, String> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("\"{s}\" is not a valid page number."));
    }
    let n: usize = s.parse().map_err(|_| format!("\"{s}\" is not a valid page number."))?;
    if n == 0 || n > total {
        return Err(format!("Page {n} is out of range (1–{total})."));
    }
    Ok(n)
}

/// Computes `(x, y, width, height)` in GDI printable-area pixels for `src_w × src_h` (`phys_mm`)
/// on a printer with `caps`.
pub fn compute_dest_rect(
    caps: GdiCaps,
    src_w: u32,
    src_h: u32,
    phys_mm: (f32, f32),
    scale: PrintScale,
) -> [i32; 4] {
    let printable_w = caps.printable_w.max(1);
    let printable_h = caps.printable_h.max(1);
    let dpi_x = caps.dpi_x.max(1) as f64;
    let dpi_y = caps.dpi_y.max(1) as f64;
    let phys_w = caps.physical_w.max(printable_w + caps.offset_x.max(0));
    let phys_h = caps.physical_h.max(printable_h + caps.offset_y.max(0));
    let off_x = caps.offset_x.max(0);
    let off_y = caps.offset_y.max(0);

    if scale == PrintScale::ActualSize && phys_mm.0.is_finite() && phys_mm.1.is_finite() && phys_mm.0 > 1.0 && phys_mm.1 > 1.0 {
        let target_w = (f64::from(phys_mm.0) / 25.4 * dpi_x).round() as i32;
        let target_h = (f64::from(phys_mm.1) / 25.4 * dpi_y).round() as i32;
        // Allow exact-sheet matches (e.g. 210 × 297 mm A4 on A4 paper within 2% tolerance) to
        // center on the full physical paper so 1:1 items stay true to physical millimetres.
        let tol_w = (phys_w as f64 * 1.02).ceil() as i32;
        let tol_h = (phys_h as f64 * 1.02).ceil() as i32;
        if target_w > 0 && target_h > 0 && target_w <= tol_w && target_h <= tol_h {
            let dest_x = (phys_w - target_w) / 2 - off_x;
            let dest_y = (phys_h - target_h) / 2 - off_y;
            return [dest_x, dest_y, target_w, target_h];
        }
    }

    // Fit cleanly inside the printable area in physical inches so asymmetric X/Y DPI never warps.
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));
    let avail_in_w = printable_w as f64 / dpi_x;
    let avail_in_h = printable_h as f64 / dpi_y;
    let in_per_px = (avail_in_w / sw).min(avail_in_h / sh);
    let dest_w = ((sw * in_per_px * dpi_x).round() as i32).clamp(1, printable_w);
    let dest_h = ((sh * in_per_px * dpi_y).round() as i32).clamp(1, printable_h);
    let dest_x = (printable_w - dest_w) / 2;
    let dest_y = (printable_h - dest_h) / 2;
    [dest_x, dest_y, dest_w, dest_h]
}

/// Converts opaque/alpha RGBA8 pixels into top-down 32-bit BGRX composited on white paper.
pub fn rgba_to_bgrx_on_white(rgba: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(rgba.len());
    for px in rgba.chunks_exact(4) {
        let a = px[3] as u32;
        let (r, g, b) = if a == 255 {
            (px[0], px[1], px[2])
        } else if a == 0 {
            (255, 255, 255)
        } else {
            let inv = 255 - a;
            (
                ((px[0] as u32 * a + 255 * inv + 127) / 255) as u8,
                ((px[1] as u32 * a + 255 * inv + 127) / 255) as u8,
                ((px[2] as u32 * a + 255 * inv + 127) / 255) as u8,
            )
        };
        out.extend_from_slice(&[b, g, r, 0xFF]);
    }
}

/// Enumerates installed printers (Windows native spooler; deterministic synthetic list in
/// demo/headless UI capture runs; empty on macOS/Linux where the OS dialog picks the printer).
pub fn enumerate_printers() -> Vec<PrinterInfo> {
    if crate::window_frame::headless() || std::env::var_os("SHINSCAN_DEMO").is_some() {
        return vec![
            PrinterInfo {
                name: "HP OfficeJet 5200 series".into(),
                port: "WSD".into(),
                driver: "HP OfficeJet 5200 series".into(),
                is_default: true,
                supports_duplex: true,
                offline: false,
            },
            PrinterInfo {
                name: "Microsoft Print to PDF".into(),
                port: "PORTPROMPT:".into(),
                driver: "Microsoft Print To PDF".into(),
                is_default: false,
                supports_duplex: false,
                offline: false,
            },
        ];
    }
    #[cfg(target_os = "windows")]
    {
        win::enumerate_printers()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// Opens the selected Windows printer driver's native `DocumentPropertiesW` sheet so the user
/// can adjust tray, media type, or driver-specific preferences. Returns `Ok(Some(devmode))` if
/// confirmed, `Ok(None)` if cancelled.
pub fn open_printer_properties(
    printer_name: &str,
    existing_devmode: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, String> {
    if crate::window_frame::headless() || std::env::var_os("SHINSCAN_DEMO").is_some() {
        return Ok(None);
    }
    #[cfg(target_os = "windows")]
    {
        win::open_printer_properties(printer_name, existing_devmode)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (printer_name, existing_devmode);
        Ok(None)
    }
}

/// Prints rasterized pages directly to `spec.printer_name` on Windows without launching the
/// legacy Win32 `PrintDlgW` dialog.
#[cfg(target_os = "windows")]
pub fn print_direct(
    pages: &[PreparedPrintPage],
    spec: &DirectPrintSpec,
    cancel: &AtomicBool,
) -> Result<rune::PrintOutcome, String> {
    if crate::window_frame::headless() {
        return Ok(rune::PrintOutcome::Unsupported);
    }
    win::print_direct(pages, spec, cancel)
}

#[cfg(not(target_os = "windows"))]
pub fn print_direct(
    _pages: &[PreparedPrintPage],
    _spec: &DirectPrintSpec,
    _cancel: &AtomicBool,
) -> Result<rune::PrintOutcome, String> {
    Ok(rune::PrintOutcome::Unsupported)
}

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::{ERROR_CANCELLED, GetLastError};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DEVMODEW, DIB_RGB_COLORS, DM_COLLATE,
        DM_COLOR, DM_COPIES, DM_DUPLEX, DM_IN_BUFFER, DM_IN_PROMPT, DM_ORIENTATION, DM_OUT_BUFFER,
        DM_PAPERSIZE, DMCOLLATE_TRUE, DMCOLOR_COLOR, DMCOLOR_MONOCHROME, DMDUP_HORIZONTAL,
        DMDUP_SIMPLEX, DMDUP_VERTICAL, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DMPAPER_A4,
        DMPAPER_LEGAL, DMPAPER_LETTER, DeleteDC, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX,
        LOGPIXELSY, PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, RGBQUAD,
        SRCCOPY, SetStretchBltMode, StretchDIBits, VERTRES,
    };
    use windows::Win32::Graphics::Printing::{
        ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW,
        PRINTER_ATTRIBUTE_WORK_OFFLINE, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
        PRINTER_HANDLE, PRINTER_INFO_2W,
    };
    use windows::Win32::Storage::Xps::{
        AbortDoc, DOCINFOW, DeviceCapabilitiesW, EndDoc, EndPage, PRINTER_DEVICE_CAPABILITIES,
        StartDocW, StartPage,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::core::{PCWSTR, PWSTR};

    use super::{
        DirectPrintSpec, GdiCaps, PreparedPrintPage, PrintColor, PrintDuplex, PrinterInfo,
        compute_dest_rect, rgba_to_bgrx_on_white,
    };

    const DC_DUPLEX: PRINTER_DEVICE_CAPABILITIES = PRINTER_DEVICE_CAPABILITIES(7);
    const IDOK: i32 = 1;

    struct PrinterGuard(PRINTER_HANDLE);
    impl Drop for PrinterGuard {
        fn drop(&mut self) {
            if !self.0.Value.is_null() {
                unsafe {
                    let _ = ClosePrinter(self.0);
                }
            }
        }
    }

    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        let mut w: Vec<u16> = s.encode_utf16().filter(|&u| u != 0).collect();
        w.push(0);
        w
    }

    unsafe fn from_pwstr(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while unsafe { *p.0.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(p.0, len) };
        OsString::from_wide(slice).to_string_lossy().into_owned()
    }

    fn default_printer_name() -> Option<String> {
        let mut len = 0u32;
        unsafe {
            let _ = GetDefaultPrinterW(None, &mut len);
        }
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let ok = unsafe { GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len) };
        if !ok.as_bool() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = OsString::from_wide(&buf[..end]).to_string_lossy().into_owned();
        (!name.is_empty()).then_some(name)
    }

    pub(super) fn enumerate_printers() -> Vec<PrinterInfo> {
        let default_name = default_printer_name();
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut needed = 0u32;
        let mut returned = 0u32;
        unsafe {
            let _ = EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut returned);
        }
        if needed == 0 {
            return Vec::new();
        }
        // 8-byte aligned backing buffer for PRINTER_INFO_2W array.
        let mut aligned = vec![0u64; (needed as usize).div_ceil(8)];
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), aligned.len() * 8)
        };
        let ok = unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                2,
                Some(&mut bytes[..needed as usize]),
                &mut needed,
                &mut returned,
            )
        };
        if ok.is_err() || returned == 0 {
            return Vec::new();
        }
        let infos = unsafe {
            std::slice::from_raw_parts(
                aligned.as_ptr().cast::<PRINTER_INFO_2W>(),
                returned as usize,
            )
        };
        let mut out = Vec::with_capacity(infos.len());
        for info in infos {
            let name = unsafe { from_pwstr(info.pPrinterName) };
            if name.is_empty() {
                continue;
            }
            let port = unsafe { from_pwstr(info.pPortName) };
            let driver = unsafe { from_pwstr(info.pDriverName) };
            let name_w = to_wide(&name);
            let port_w = to_wide(&port);
            let duplex_cap = unsafe {
                DeviceCapabilitiesW(
                    PCWSTR(name_w.as_ptr()),
                    PCWSTR(port_w.as_ptr()),
                    DC_DUPLEX,
                    None,
                    None,
                )
            };
            let is_default = default_name
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(&name));
            let offline = (info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE) != 0;
            out.push(PrinterInfo {
                name,
                port,
                driver,
                is_default,
                supports_duplex: duplex_cap > 0,
                offline,
            });
        }
        out.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out
    }

    fn fetch_devmode(
        h_printer: PRINTER_HANDLE,
        name_w: &[u16],
        existing: Option<&[u8]>,
    ) -> Result<Vec<u64>, String> {
        let size = unsafe {
            DocumentPropertiesW(None, h_printer, PCWSTR(name_w.as_ptr()), None, None, 0)
        };
        if size <= 0 || (size as usize) < std::mem::size_of::<DEVMODEW>() {
            return Err("Could not query printer configuration (DEVMODE).".into());
        }
        let byte_len = size as usize;
        let mut buf = vec![0u64; byte_len.div_ceil(8)];
        let out_ptr = buf.as_mut_ptr().cast::<DEVMODEW>();
        if let Some(prev) = existing.filter(|b| b.len() == byte_len) {
            unsafe {
                std::ptr::copy_nonoverlapping(prev.as_ptr(), buf.as_mut_ptr().cast::<u8>(), byte_len);
            }
            return Ok(buf);
        }
        let res = unsafe {
            DocumentPropertiesW(
                None,
                h_printer,
                PCWSTR(name_w.as_ptr()),
                Some(out_ptr),
                None,
                DM_OUT_BUFFER.0,
            )
        };
        if res < 0 {
            return Err("Could not read default printer settings.".into());
        }
        Ok(buf)
    }

    pub(super) fn open_printer_properties(
        printer_name: &str,
        existing_devmode: Option<&[u8]>,
    ) -> Result<Option<Vec<u8>>, String> {
        let name_w = to_wide(printer_name);
        let mut handle = PRINTER_HANDLE::default();
        unsafe { OpenPrinterW(PCWSTR(name_w.as_ptr()), &mut handle, None) }
            .map_err(|e| format!("Could not open printer \"{printer_name}\": {e}"))?;
        let _guard = PrinterGuard(handle);

        let mut buf = fetch_devmode(handle, &name_w, existing_devmode)?;
        let size = unsafe {
            DocumentPropertiesW(None, handle, PCWSTR(name_w.as_ptr()), None, None, 0)
        } as usize;
        let hwnd = unsafe { GetActiveWindow() };
        let dm_ptr = buf.as_mut_ptr().cast::<DEVMODEW>();
        let rc = unsafe {
            DocumentPropertiesW(
                (!hwnd.is_invalid()).then_some(hwnd),
                handle,
                PCWSTR(name_w.as_ptr()),
                Some(dm_ptr),
                Some(dm_ptr.cast_const()),
                DM_IN_BUFFER.0 | DM_OUT_BUFFER.0 | DM_IN_PROMPT.0,
            )
        };
        if rc == IDOK {
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size) };
            Ok(Some(bytes.to_vec()))
        } else {
            Ok(None)
        }
    }

    pub(super) fn print_direct(
        pages: &[PreparedPrintPage],
        spec: &DirectPrintSpec,
        cancel: &AtomicBool,
    ) -> Result<rune::PrintOutcome, String> {
        if pages.is_empty() {
            return Err("Nothing to print.".into());
        }
        let name_w = to_wide(&spec.printer_name);
        let mut handle = PRINTER_HANDLE::default();
        unsafe { OpenPrinterW(PCWSTR(name_w.as_ptr()), &mut handle, None) }
            .map_err(|e| format!("Could not open printer \"{}\": {e}", spec.printer_name))?;
        let _printer = PrinterGuard(handle);

        let mut dm_buf = fetch_devmode(handle, &name_w, spec.devmode_override.as_deref())?;
        let dm_ptr = dm_buf.as_mut_ptr().cast::<DEVMODEW>();
        unsafe {
            let dm = &mut *dm_ptr;
            dm.dmFields |= DM_ORIENTATION | DM_COPIES | DM_COLOR;
            dm.Anonymous1.Anonymous1.dmOrientation = match spec.orientation {
                rune::PageOrientation::Portrait => DMORIENT_PORTRAIT as i16,
                rune::PageOrientation::Landscape => DMORIENT_LANDSCAPE as i16,
            };
            dm.Anonymous1.Anonymous1.dmCopies = spec.copies.clamp(1, i16::MAX as u32) as i16;
            if spec.copies > 1 && pages.len() > 1 {
                dm.dmFields |= DM_COLLATE;
                dm.dmCollate = DMCOLLATE_TRUE;
            }
            dm.dmColor = match spec.color {
                PrintColor::Color => DMCOLOR_COLOR,
                PrintColor::Grayscale => DMCOLOR_MONOCHROME,
            };
            if let Some(paper_id) = match spec.paper {
                rune::PaperSize::A4 => Some(DMPAPER_A4 as i16),
                rune::PaperSize::Letter => Some(DMPAPER_LETTER as i16),
                rune::PaperSize::Legal => Some(DMPAPER_LEGAL as i16),
                rune::PaperSize::Custom { .. } => None,
            } {
                dm.dmFields |= DM_PAPERSIZE;
                dm.Anonymous1.Anonymous1.dmPaperSize = paper_id;
            }
            match spec.duplex {
                PrintDuplex::Off => {
                    dm.dmFields |= DM_DUPLEX;
                    dm.dmDuplex = DMDUP_SIMPLEX;
                }
                PrintDuplex::LongEdge => {
                    dm.dmFields |= DM_DUPLEX;
                    dm.dmDuplex = DMDUP_VERTICAL;
                }
                PrintDuplex::ShortEdge => {
                    dm.dmFields |= DM_DUPLEX;
                    dm.dmDuplex = DMDUP_HORIZONTAL;
                }
            }
            let _ = DocumentPropertiesW(
                None,
                handle,
                PCWSTR(name_w.as_ptr()),
                Some(dm_ptr),
                Some(dm_ptr.cast_const()),
                DM_IN_BUFFER.0 | DM_OUT_BUFFER.0,
            );
        }

        let driver_w = to_wide("WINSPOOL");
        let hdc = unsafe {
            CreateDCW(
                PCWSTR(driver_w.as_ptr()),
                PCWSTR(name_w.as_ptr()),
                PCWSTR::null(),
                Some(dm_ptr.cast_const()),
            )
        };
        if hdc.is_invalid() {
            return Err(format!("Could not connect to printer \"{}\".", spec.printer_name));
        }
        let _dc = DcGuard(hdc);

        let caps = unsafe {
            GdiCaps {
                physical_w: GetDeviceCaps(Some(hdc), PHYSICALWIDTH),
                physical_h: GetDeviceCaps(Some(hdc), PHYSICALHEIGHT),
                offset_x: GetDeviceCaps(Some(hdc), PHYSICALOFFSETX),
                offset_y: GetDeviceCaps(Some(hdc), PHYSICALOFFSETY),
                printable_w: GetDeviceCaps(Some(hdc), HORZRES),
                printable_h: GetDeviceCaps(Some(hdc), VERTRES),
                dpi_x: GetDeviceCaps(Some(hdc), LOGPIXELSX),
                dpi_y: GetDeviceCaps(Some(hdc), LOGPIXELSY),
            }
        };

        let doc_w = to_wide(&spec.job_name);
        let doc_info = DOCINFOW {
            cbSize: std::mem::size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(doc_w.as_ptr()),
            lpszOutput: PCWSTR::null(),
            lpszDatatype: PCWSTR::null(),
            fwType: 0,
        };
        let job_id = unsafe { StartDocW(hdc, &doc_info) };
        if job_id <= 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_CANCELLED {
                return Ok(rune::PrintOutcome::Cancelled);
            }
            return Err(format!("StartDocW failed on \"{}\" (code {job_id}).", spec.printer_name));
        }

        unsafe {
            let _ = SetStretchBltMode(hdc, HALFTONE);
        }

        let mut bgrx = Vec::new();
        for (idx, page) in pages.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                unsafe {
                    let _ = AbortDoc(hdc);
                }
                return Ok(rune::PrintOutcome::Cancelled);
            }
            if unsafe { StartPage(hdc) } <= 0 {
                unsafe {
                    let _ = AbortDoc(hdc);
                }
                return Err(format!("Printer rejected page {}.", idx + 1));
            }

            let [dx, dy, dw, dh] = compute_dest_rect(caps, page.width, page.height, page.phys_mm, spec.scale);
            rgba_to_bgrx_on_white(&page.rgba, &mut bgrx);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: page.width as i32,
                    biHeight: -(page.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: bgrx.len() as u32,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default()],
            };
            let lines = unsafe {
                StretchDIBits(
                    hdc,
                    dx,
                    dy,
                    dw,
                    dh,
                    0,
                    0,
                    page.width as i32,
                    page.height as i32,
                    Some(bgrx.as_ptr().cast()),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                )
            };
            if lines == 0 {
                unsafe {
                    let _ = AbortDoc(hdc);
                }
                return Err(format!("Failed to send image data for page {}.", idx + 1));
            }
            if unsafe { EndPage(hdc) } <= 0 {
                unsafe {
                    let _ = AbortDoc(hdc);
                }
                return Err(format!("Printer failed finishing page {}.", idx + 1));
            }
        }

        if unsafe { EndDoc(hdc) } <= 0 {
            return Err("Printer failed finalizing the print job.".into());
        }
        Ok(rune::PrintOutcome::Submitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_range_parser_handles_singles_ranges_dedupe_and_errors() {
        assert_eq!(parse_page_range("1", 4).unwrap(), vec![0]);
        assert_eq!(parse_page_range("1-3, 4", 4).unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(parse_page_range("4, 2-3, 2", 5).unwrap(), vec![1, 2, 3]);
        assert!(parse_page_range("", 4).is_err());
        assert!(parse_page_range("0", 4).is_err());
        assert!(parse_page_range("5", 4).is_err());
        assert!(parse_page_range("4-2", 4).is_err());
        assert!(parse_page_range("1, , 3", 4).is_err());
        assert!(parse_page_range("abc", 4).is_err());
    }

    #[test]
    fn gdi_dest_rect_respects_fit_and_actual_size_physical_scale() {
        // 600 dpi A4 printer (4961 × 7016 px physical, 100 px hardware margins each side).
        let caps = GdiCaps {
            physical_w: 4961,
            physical_h: 7016,
            offset_x: 100,
            offset_y: 100,
            printable_w: 4761,
            printable_h: 6816,
            dpi_x: 600,
            dpi_y: 600,
        };
        // Fit: scales inside printable_w × printable_h without clipping.
        let [fx, fy, fw, fh] = compute_dest_rect(caps, 2480, 3508, (210.0, 297.0), PrintScale::Fit);
        assert!(fx >= 0 && fy >= 0 && fx + fw <= caps.printable_w && fy + fh <= caps.printable_h);

        // ActualSize: 210 × 297 mm A4 at 600 dpi = 4961 × 7016 px, centered at (-100, -100)
        // so physical millimetres on the sheet stay 1:1 with zero margin shrinkage.
        let [ax, ay, aw, ah] = compute_dest_rect(caps, 2480, 3508, (210.0, 297.0), PrintScale::ActualSize);
        assert_eq!((ax, ay, aw, ah), (-100, -100, 4961, 7016));

        // ActualSize for an ID card (85.6 × 54.0 mm) prints at exact 2022 × 1276 device pixels.
        let [cx, cy, cw, ch] = compute_dest_rect(caps, 1011, 638, (85.6, 54.0), PrintScale::ActualSize);
        assert!((cw - 2022).abs() <= 2 && (ch - 1276).abs() <= 2);
        assert!(cx > 0 && cy > 0);
    }

    #[test]
    fn rgba_to_bgrx_composites_alpha_onto_white() {
        let mut out = Vec::new();
        rgba_to_bgrx_on_white(&[200, 100, 50, 255, 0, 0, 0, 0, 0, 0, 0, 128], &mut out);
        assert_eq!(&out[0..4], &[50, 100, 200, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[127, 127, 127, 255]);
    }
}
