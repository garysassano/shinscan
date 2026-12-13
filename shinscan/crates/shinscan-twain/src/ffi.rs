//! The parts of `twain.h` (TWAIN 2.4) and Win32 the helper uses. TWAIN structures are packed to
//! 2 bytes on Windows (`#pragma pack(2)`), hence `packed(2)`.

#![allow(dead_code, clippy::upper_case_acronyms)]

use std::ffi::c_void;

pub type Str32 = [u8; 34];

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub language: u16,
    pub country: u16,
    pub info: Str32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct Identity {
    pub id: u32,
    pub version: Version,
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub supported_groups: u32,
    pub manufacturer: Str32,
    pub product_family: Str32,
    pub product_name: Str32,
}

impl Identity {
    pub fn zeroed() -> Identity {
        // SAFETY: a plain-data struct of integers and byte arrays; all zeroes is valid.
        unsafe { std::mem::zeroed() }
    }
    pub fn name(&self) -> String {
        let n = self.product_name;
        str32(&n)
    }
    pub fn maker(&self) -> String {
        let n = self.manufacturer;
        str32(&n)
    }
}

pub fn str32(s: &Str32) -> String {
    let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
    // TWAIN strings are in the system code page; ASCII covers every product name seen so far.
    s[..end].iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect()
}

pub fn to_str32(v: &str) -> Str32 {
    let mut out = [0u8; 34];
    for (o, b) in out.iter_mut().zip(v.bytes().take(33)) {
        *o = b;
    }
    out
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct Fix32 {
    pub whole: i16,
    pub frac: u16,
}

impl Fix32 {
    pub fn from_f32(v: f32) -> Fix32 {
        let x = (v as f64 * 65536.0 + 0.5).floor() as i32;
        Fix32 { whole: (x >> 16) as i16, frac: (x & 0xffff) as u16 }
    }
    pub fn to_f32(self) -> f32 {
        self.whole as f32 + self.frac as f32 / 65536.0
    }
    /// As it sits in a container's 32-bit item.
    pub fn bits(self) -> u32 {
        (self.whole as u16 as u32) | ((self.frac as u32) << 16)
    }
    pub fn from_bits(v: u32) -> Fix32 {
        Fix32 { whole: (v & 0xffff) as u16 as i16, frac: (v >> 16) as u16 }
    }
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct Frame {
    pub left: Fix32,
    pub top: Fix32,
    pub right: Fix32,
    pub bottom: Fix32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct ImageLayout {
    pub frame: Frame,
    pub document_number: u32,
    pub page_number: u32,
    pub frame_number: u32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct ImageInfo {
    pub x_resolution: Fix32,
    pub y_resolution: Fix32,
    pub image_width: i32,
    pub image_length: i32,
    pub samples_per_pixel: i16,
    pub bits_per_sample: [i16; 8],
    pub bits_per_pixel: i16,
    pub planar: u16,
    pub pixel_type: i16,
    pub compression: u16,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct SetupMemXfer {
    pub min_buf_size: u32,
    pub max_buf_size: u32,
    pub preferred: u32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct Memory {
    pub flags: u32,
    pub length: u32,
    pub the_mem: *mut c_void,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct ImageMemXfer {
    pub compression: u16,
    pub bytes_per_row: u32,
    pub columns: u32,
    pub rows: u32,
    pub x_offset: u32,
    pub y_offset: u32,
    pub bytes_written: u32,
    pub memory: Memory,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct UserInterface {
    pub show_ui: u16,
    pub modal_ui: u16,
    pub h_parent: *mut c_void,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct PendingXfers {
    pub count: u16,
    pub eoj: u32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct Event {
    pub p_event: *mut c_void,
    pub message: u16,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy)]
pub struct Capability {
    pub cap: u16,
    pub con_type: u16,
    pub h_container: *mut c_void,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct OneValue {
    pub item_type: u16,
    pub item: u32,
}

#[repr(C, packed(2))]
#[derive(Clone, Copy, Default)]
pub struct Status {
    pub condition_code: u16,
    pub data: u16,
}

pub type DsmEntry = unsafe extern "system" fn(*mut Identity, *mut Identity, u32, u16, u16, *mut c_void) -> u16;

// Data groups and argument types.
pub const DG_CONTROL: u32 = 0x1;
pub const DG_IMAGE: u32 = 0x2;
pub const DAT_CAPABILITY: u16 = 0x0001;
pub const DAT_EVENT: u16 = 0x0002;
pub const DAT_IDENTITY: u16 = 0x0003;
pub const DAT_PARENT: u16 = 0x0004;
pub const DAT_PENDINGXFERS: u16 = 0x0005;
pub const DAT_SETUPMEMXFER: u16 = 0x0006;
pub const DAT_STATUS: u16 = 0x0008;
pub const DAT_USERINTERFACE: u16 = 0x0009;
pub const DAT_IMAGEINFO: u16 = 0x0101;
pub const DAT_IMAGELAYOUT: u16 = 0x0102;
pub const DAT_IMAGEMEMXFER: u16 = 0x0103;

// Messages.
pub const MSG_GET: u16 = 0x0001;
pub const MSG_GETCURRENT: u16 = 0x0002;
pub const MSG_GETFIRST: u16 = 0x0004;
pub const MSG_GETNEXT: u16 = 0x0005;
pub const MSG_SET: u16 = 0x0006;
pub const MSG_RESET: u16 = 0x0007;
pub const MSG_XFERREADY: u16 = 0x0101;
pub const MSG_CLOSEDSREQ: u16 = 0x0102;
pub const MSG_CLOSEDSOK: u16 = 0x0103;
pub const MSG_OPENDSM: u16 = 0x0301;
pub const MSG_CLOSEDSM: u16 = 0x0302;
pub const MSG_OPENDS: u16 = 0x0401;
pub const MSG_CLOSEDS: u16 = 0x0402;
pub const MSG_DISABLEDS: u16 = 0x0501;
pub const MSG_ENABLEDS: u16 = 0x0502;
pub const MSG_PROCESSEVENT: u16 = 0x0601;
pub const MSG_ENDXFER: u16 = 0x0701;
pub const MSG_RESET_XFERS: u16 = 0x0007;

// Return codes.
pub const TWRC_SUCCESS: u16 = 0;
pub const TWRC_FAILURE: u16 = 1;
pub const TWRC_CHECKSTATUS: u16 = 2;
pub const TWRC_CANCEL: u16 = 3;
pub const TWRC_DSEVENT: u16 = 4;
pub const TWRC_NOTDSEVENT: u16 = 5;
pub const TWRC_XFERDONE: u16 = 6;
pub const TWRC_ENDOFLIST: u16 = 7;

// Containers and item types.
pub const TWON_ARRAY: u16 = 3;
pub const TWON_ENUMERATION: u16 = 4;
pub const TWON_ONEVALUE: u16 = 5;
pub const TWON_RANGE: u16 = 6;
pub const TWON_DONTCARE16: u16 = 0xffff;
pub const TWON_DONTCARE32: u32 = 0xffff_ffff;
pub const TWTY_INT8: u16 = 0;
pub const TWTY_INT16: u16 = 1;
pub const TWTY_INT32: u16 = 2;
pub const TWTY_UINT8: u16 = 3;
pub const TWTY_UINT16: u16 = 4;
pub const TWTY_UINT32: u16 = 5;
pub const TWTY_BOOL: u16 = 6;
pub const TWTY_FIX32: u16 = 7;

// Capabilities.
pub const CAP_XFERCOUNT: u16 = 0x0001;
pub const ICAP_PIXELTYPE: u16 = 0x0101;
pub const ICAP_UNITS: u16 = 0x0102;
pub const ICAP_XFERMECH: u16 = 0x0103;
pub const CAP_FEEDERENABLED: u16 = 0x1002;
pub const CAP_FEEDERLOADED: u16 = 0x1003;
pub const CAP_INDICATORS: u16 = 0x100b;
pub const CAP_DUPLEX: u16 = 0x1012;
pub const CAP_DUPLEXENABLED: u16 = 0x1013;
pub const ICAP_PHYSICALWIDTH: u16 = 0x1111;
pub const ICAP_PHYSICALHEIGHT: u16 = 0x1112;
pub const ICAP_XRESOLUTION: u16 = 0x1118;
pub const ICAP_YRESOLUTION: u16 = 0x1119;
pub const ICAP_LIGHTPATH: u16 = 0x111e;
pub const ICAP_PIXELFLAVOR: u16 = 0x111f;
pub const ICAP_PLANARCHUNKY: u16 = 0x1120;
pub const ICAP_BITDEPTH: u16 = 0x112b;

pub const TWPT_BW: u16 = 0;
pub const TWPT_GRAY: u16 = 1;
pub const TWPT_RGB: u16 = 2;
pub const TWUN_INCHES: u16 = 0;
pub const TWSX_MEMORY: u16 = 2;
pub const TWLP_REFLECTIVE: u16 = 0;
pub const TWLP_TRANSMISSIVE: u16 = 1;
pub const TWPC_CHUNKY: u16 = 0;
pub const TWPF_CHOCOLATE: u16 = 0;
pub const TWMF_APPOWNS: u32 = 0x1;
pub const TWMF_POINTER: u32 = 0x8;
pub const TWCP_NONE: u16 = 0;

// Win32, the little the helper needs.
#[repr(C)]
pub struct Msg {
    pub hwnd: *mut c_void,
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
    pub time: u32,
    pub pt: [i32; 2],
    pub private: u32,
}

pub const GHND: u32 = 0x0042;
pub const PM_REMOVE: u32 = 0x0001;
pub const WS_POPUP: u32 = 0x8000_0000;

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
    pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    pub fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    pub fn GlobalLock(h: *mut c_void) -> *mut c_void;
    pub fn GlobalUnlock(h: *mut c_void) -> i32;
    pub fn GlobalFree(h: *mut c_void) -> *mut c_void;
    pub fn Sleep(ms: u32);
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: *mut c_void, menu: *mut c_void, inst: *mut c_void, param: *mut c_void) -> *mut c_void;
    pub fn DestroyWindow(hwnd: *mut c_void) -> i32;
    pub fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    pub fn TranslateMessage(msg: *const Msg) -> i32;
    pub fn DispatchMessageW(msg: *const Msg) -> isize;
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes from `twain.h` with `#pragma pack(2)`; a wrong one corrupts every call.
    #[test]
    fn structures_match_twain_h() {
        assert_eq!(size_of::<Version>(), 42);
        assert_eq!(size_of::<Identity>(), 156);
        assert_eq!(size_of::<Fix32>(), 4);
        assert_eq!(size_of::<Frame>(), 16);
        assert_eq!(size_of::<ImageLayout>(), 28);
        assert_eq!(size_of::<ImageInfo>(), 42);
        assert_eq!(size_of::<SetupMemXfer>(), 12);
        assert_eq!(size_of::<PendingXfers>(), 6);
        assert_eq!(size_of::<OneValue>(), 6);
        assert_eq!(size_of::<Memory>(), 8 + size_of::<usize>());
        assert_eq!(size_of::<ImageMemXfer>(), 26 + size_of::<Memory>());
        assert_eq!(size_of::<Capability>(), 4 + size_of::<usize>());
    }

    #[test]
    fn fix32_round_trips() {
        for v in [0.0f32, 1.0, 8.5, 300.0, 1200.0, -2.25, 11.69] {
            let f = Fix32::from_f32(v);
            assert!((Fix32::from_bits(f.bits()).to_f32() - v).abs() < 1e-4, "{v}");
        }
    }
}
