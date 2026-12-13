//! A TWAIN session: DSM open (state 3), a source open (4), enabled (5), transferring (6–7).

use std::ffi::c_void;
use std::io::Write;
use std::ptr::{null_mut, read_unaligned};
use std::time::{Duration, Instant};

use crate::ffi::*;

/// How long a source may take between being enabled and saying a page is ready.
const READY_WAIT: Duration = Duration::from_secs(180);

pub fn run(args: Vec<String>) -> i32 {
    let out = std::io::stdout();
    let mut out = out.lock();
    let result = match args.first().map(String::as_str) {
        Some("list") => Dsm::open().and_then(|mut d| d.list(&mut out)),
        Some("caps") if args.len() >= 2 => Dsm::open().and_then(|mut d| d.caps(&args[1], &mut out)),
        Some("scan") if args.len() >= 6 => Dsm::open().and_then(|mut d| d.scan(&args[1..], &mut out)),
        _ => Err(("Protocol", "usage: list | caps <name> | scan <name> <source> <dpi> <mode> <bits> [x y w h]".to_owned())),
    };
    match result {
        Ok(()) => {
            let _ = writeln!(out, "D");
            0
        }
        Err((kind, msg)) => {
            let _ = writeln!(out, "E {kind} {}", msg.replace('\n', " "));
            1
        }
    }
}

type Fail = (&'static str, String);

struct Dsm {
    entry: DsmEntry,
    app: Identity,
    hwnd: *mut c_void,
    ds: Option<Identity>,
    enabled: bool,
}

#[derive(Debug)]
enum Cap {
    One(u32),
    List(Vec<u32>),
    Range { min: u32, max: u32, step: u32 },
}

impl Cap {
    fn values(&self) -> Vec<u32> {
        match self {
            Cap::One(v) => vec![*v],
            Cap::List(v) => v.clone(),
            Cap::Range { min, max, .. } => vec![*min, *max],
        }
    }
}

fn item_size(ty: u16) -> usize {
    match ty {
        TWTY_INT8 | TWTY_UINT8 => 1,
        TWTY_INT16 | TWTY_UINT16 | TWTY_BOOL => 2,
        _ => 4,
    }
}

/// Reads one item of type `ty` at `p` as a 32-bit value (FIX32 keeps its bits).
unsafe fn read_item(p: *const u8, ty: u16) -> u32 {
    // SAFETY: the caller points `p` inside a locked container of at least one item of `ty`.
    unsafe {
        match item_size(ty) {
            1 => *p as u32,
            2 => read_unaligned(p as *const u16) as u32,
            _ => read_unaligned(p as *const u32),
        }
    }
}

impl Dsm {
    fn open() -> Result<Dsm, Fail> {
        // TWAIN 2 DSM first; a 32-bit helper falls back to the old twain_32.dll in Windows.
        let names: &[&str] = if cfg!(target_pointer_width = "64") { &["TWAINDSM.dll"] } else { &["TWAINDSM.dll", "twain_32.dll"] };
        let mut entry = None;
        for n in names {
            // SAFETY: plain Win32 calls with NUL-terminated strings.
            let h = unsafe { LoadLibraryW(wide(n).as_ptr()) };
            if h.is_null() {
                continue;
            }
            let f = unsafe { GetProcAddress(h, c"DSM_Entry".as_ptr() as *const u8) };
            if !f.is_null() {
                // SAFETY: DSM_Entry has this signature in every TWAIN DSM.
                entry = Some(unsafe { std::mem::transmute::<*mut c_void, DsmEntry>(f) });
                break;
            }
        }
        let entry = entry.ok_or(("Unreachable", "no TWAIN source manager is installed (TWAINDSM.dll)".to_owned()))?;
        let mut app = Identity::zeroed();
        app.version = Version { major: 0, minor: 1, language: 2 /* TWLG_ENGLISH */, country: 1 /* TWCY_USA */, info: to_str32("ShinScan") };
        app.protocol_major = 2;
        app.protocol_minor = 4;
        app.supported_groups = DG_CONTROL | DG_IMAGE;
        app.manufacturer = to_str32("ShinScan");
        app.product_family = to_str32("ShinScan");
        app.product_name = to_str32("ShinScan");
        // A hidden window: the parent the DSM wants and the queue the source posts events to.
        let hwnd = unsafe { CreateWindowExW(0, wide("STATIC").as_ptr(), wide("ShinScan TWAIN").as_ptr(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), GetModuleHandleW(std::ptr::null()), null_mut()) };
        let mut d = Dsm { entry, app, hwnd, ds: None, enabled: false };
        let mut parent = hwnd;
        let rc = d.call(None, DG_CONTROL, DAT_PARENT, MSG_OPENDSM, &mut parent as *mut _ as *mut c_void);
        if rc != TWRC_SUCCESS {
            return Err(("Unreachable", format!("the TWAIN source manager didn't open (code {rc})")));
        }
        Ok(d)
    }

    fn call(&mut self, to_ds: Option<()>, dg: u32, dat: u16, msg: u16, data: *mut c_void) -> u16 {
        let mut ds = self.ds;
        let dest = match (to_ds, ds.as_mut()) {
            (Some(()), Some(d)) => d as *mut Identity,
            _ => null_mut(),
        };
        // SAFETY: `entry` is DSM_Entry; `data` points at the structure `dat`/`msg` ask for.
        unsafe { (self.entry)(&mut self.app, dest, dg, dat, msg, data) }
    }

    fn ds_call(&mut self, dg: u32, dat: u16, msg: u16, data: *mut c_void) -> u16 {
        self.call(Some(()), dg, dat, msg, data)
    }

    /// Why the last call to the source failed, as words.
    fn status(&mut self) -> String {
        let mut st = Status::default();
        let rc = self.ds_call(DG_CONTROL, DAT_STATUS, MSG_GET, &mut st as *mut _ as *mut c_void);
        let code = if rc == TWRC_SUCCESS { st.condition_code } else { 1 };
        match code {
            1 => "the driver failed".into(),
            2 => "not enough memory".into(),
            3 => "no source".into(),
            4 => "the source is in use".into(),
            9 => "a setting was refused".into(),
            0x0b => "the scanner is busy".into(),
            0x14 | 0x1d => "the feeder is empty".into(),
            0x15 => "the paper jammed".into(),
            0x1b => "the scanner's lid is open".into(),
            0x1c => "the scanner isn't connected or is off".into(),
            c => format!("TWAIN condition {c}"),
        }
    }

    fn sources(&mut self) -> Vec<Identity> {
        let mut out = Vec::new();
        let mut id = Identity::zeroed();
        let mut rc = self.call(None, DG_CONTROL, DAT_IDENTITY, MSG_GETFIRST, &mut id as *mut _ as *mut c_void);
        while rc == TWRC_SUCCESS && out.len() < 64 {
            out.push(id);
            id = Identity::zeroed();
            rc = self.call(None, DG_CONTROL, DAT_IDENTITY, MSG_GETNEXT, &mut id as *mut _ as *mut c_void);
        }
        out
    }

    fn list(&mut self, out: &mut impl Write) -> Result<(), Fail> {
        for s in self.sources() {
            let fam = s.product_family;
            let _ = writeln!(out, "S\t{}\t{}\t{}", s.name(), s.maker(), str32(&fam));
        }
        Ok(())
    }

    fn open_source(&mut self, name: &str) -> Result<(), Fail> {
        let mut id = self.sources().into_iter().find(|s| s.name() == name).ok_or(("Unreachable", format!("no TWAIN source named {name}")))?;
        let rc = self.call(None, DG_CONTROL, DAT_IDENTITY, MSG_OPENDS, &mut id as *mut _ as *mut c_void);
        if rc != TWRC_SUCCESS {
            return Err(("Unreachable", format!("{name} didn't open (code {rc})")));
        }
        self.ds = Some(id);
        Ok(())
    }

    fn get(&mut self, cap: u16) -> Option<Cap> {
        self.get_as(cap, MSG_GET)
    }

    fn get_as(&mut self, cap: u16, msg: u16) -> Option<Cap> {
        let mut c = Capability { cap, con_type: TWON_DONTCARE16, h_container: null_mut() };
        let rc = self.ds_call(DG_CONTROL, DAT_CAPABILITY, msg, &mut c as *mut _ as *mut c_void);
        if rc != TWRC_SUCCESS || c.h_container.is_null() {
            return None;
        }
        // SAFETY: the source returned a global handle holding the container `con_type` says.
        let v = unsafe {
            let p = GlobalLock(c.h_container) as *const u8;
            let v = if p.is_null() {
                None
            } else {
                let ty = read_unaligned(p as *const u16);
                match c.con_type {
                    TWON_ONEVALUE => Some(Cap::One(read_item(p.add(2), ty))),
                    TWON_ENUMERATION | TWON_ARRAY => {
                        let n = read_unaligned(p.add(2) as *const u32) as usize;
                        // ENUMERATION: type, count, current, default, items; ARRAY: type, count, items.
                        let start = if c.con_type == TWON_ENUMERATION { 14 } else { 6 };
                        let items = (0..n.min(4096)).map(|i| read_item(p.add(start + i * item_size(ty)), ty)).collect();
                        Some(Cap::List(items))
                    }
                    TWON_RANGE => Some(Cap::Range { min: read_unaligned(p.add(2) as *const u32), max: read_unaligned(p.add(6) as *const u32), step: read_unaligned(p.add(10) as *const u32) }),
                    _ => None,
                }
            };
            GlobalUnlock(c.h_container);
            GlobalFree(c.h_container);
            v
        };
        v
    }

    fn set(&mut self, cap: u16, ty: u16, item: u32) -> bool {
        // SAFETY: a fresh global block holding one TW_ONEVALUE, freed after the call.
        unsafe {
            let h = GlobalAlloc(GHND, size_of::<OneValue>());
            if h.is_null() {
                return false;
            }
            let p = GlobalLock(h) as *mut OneValue;
            p.write_unaligned(OneValue { item_type: ty, item });
            GlobalUnlock(h);
            let mut c = Capability { cap, con_type: TWON_ONEVALUE, h_container: h };
            let rc = self.ds_call(DG_CONTROL, DAT_CAPABILITY, MSG_SET, &mut c as *mut _ as *mut c_void);
            GlobalFree(h);
            rc == TWRC_SUCCESS || rc == TWRC_CHECKSTATUS
        }
    }

    fn caps(&mut self, name: &str, out: &mut impl Write) -> Result<(), Fail> {
        self.open_source(name)?;
        let fix = |v: u32| Fix32::from_bits(v).to_f32();
        let res: Vec<u32> = match self.get(ICAP_XRESOLUTION) {
            Some(Cap::Range { min, max, step, .. }) => {
                let (lo, hi, st) = (fix(min), fix(max), fix(step).max(1.0));
                let mut r: Vec<u32> = [50, 75, 100, 150, 200, 240, 300, 400, 600, 800, 1200, 1600, 2400, 3200, 4800, 6400, 9600, 12800]
                    .into_iter()
                    .filter(|&d| d as f32 >= lo - 0.5 && d as f32 <= hi + 0.5 && ((d as f32 - lo) / st - ((d as f32 - lo) / st).round()).abs() < 0.01)
                    .collect();
                if r.is_empty() {
                    r = vec![lo.round() as u32, hi.round() as u32];
                }
                r
            }
            Some(c) => c.values().into_iter().map(|v| fix(v).round() as u32).collect(),
            None => vec![300],
        };
        let modes: Vec<&str> = self.get(ICAP_PIXELTYPE).map_or(vec![2], |c| c.values()).into_iter().filter_map(|v| match v as u16 { TWPT_BW => Some("bw"), TWPT_GRAY => Some("gray"), TWPT_RGB => Some("color"), _ => None }).collect();
        // Bit depth per sample, read with colour selected (some sources say 24/48 per pixel).
        self.set(ICAP_PIXELTYPE, TWTY_UINT16, TWPT_RGB as u32);
        let mut bits: Vec<u32> = self.get(ICAP_BITDEPTH).map_or(vec![8], |c| c.values()).into_iter().map(|b| if b >= 24 { b / 3 } else { b }).filter(|b| *b == 8 || *b == 16).collect();
        bits.sort();
        bits.dedup();
        if bits.is_empty() {
            bits.push(8);
        }
        let feeder = self.get(CAP_FEEDERENABLED).is_some();
        // The feeder's paper sensor, when it has one (L: 1 loaded, 0 empty, - unknown).
        if feeder {
            self.set(CAP_FEEDERENABLED, TWTY_BOOL, 1);
        }
        let loaded = if feeder { self.get(CAP_FEEDERLOADED).map(|c| c.values()[0] != 0) } else { None };
        let duplex = self.get(CAP_DUPLEX).is_some_and(|c| c.values().iter().any(|&v| v != 0));
        let film = self.get(ICAP_LIGHTPATH).is_some_and(|c| c.values().contains(&(TWLP_TRANSMISSIVE as u32)));
        let w = self.get(ICAP_PHYSICALWIDTH).map_or(8.5, |c| fix(c.values()[0]));
        let h = self.get(ICAP_PHYSICALHEIGHT).map_or(11.69, |c| fix(c.values()[0]));
        let join = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let _ = writeln!(out, "R\t{}", join(&res));
        let _ = writeln!(out, "M\t{}", modes.join(","));
        let _ = writeln!(out, "B\t{}", join(&bits));
        let _ = writeln!(out, "F\t{}", feeder as u8);
        let _ = writeln!(out, "D\t{}", duplex as u8);
        let _ = writeln!(out, "T\t{}", film as u8);
        let _ = writeln!(out, "A\t{w}\t{h}");
        let _ = writeln!(out, "L\t{}", loaded.map_or("-", |l| if l { "1" } else { "0" }));
        Ok(())
    }

    fn scan(&mut self, a: &[String], out: &mut impl Write) -> Result<(), Fail> {
        let (name, source, dpi, mode, bits) = (&a[0], a[1].as_str(), a[2].parse::<f32>().unwrap_or(300.0), a[3].as_str(), a[4].parse::<u32>().unwrap_or(8));
        let area: Option<[f32; 4]> = (a.len() >= 9).then(|| [0, 1, 2, 3].map(|i| a[5 + i].parse().unwrap_or(0.0)));
        self.open_source(name)?;
        let px = match mode {
            "bw" => TWPT_BW,
            "gray" => TWPT_GRAY,
            _ => TWPT_RGB,
        };
        self.set(ICAP_XFERMECH, TWTY_UINT16, TWSX_MEMORY as u32);
        self.set(ICAP_UNITS, TWTY_UINT16, TWUN_INCHES as u32);
        self.set(CAP_INDICATORS, TWTY_BOOL, 0);
        let fed = matches!(source, "adf" | "duplex");
        self.set(CAP_FEEDERENABLED, TWTY_BOOL, fed as u32);
        if fed {
            self.set(CAP_DUPLEXENABLED, TWTY_BOOL, (source == "duplex") as u32);
        }
        self.set(CAP_XFERCOUNT, TWTY_INT16, if fed { 0xffff } else { 1 });
        self.set(ICAP_LIGHTPATH, TWTY_UINT16, if source == "film" { TWLP_TRANSMISSIVE } else { TWLP_REFLECTIVE } as u32);
        if !self.set(ICAP_PIXELTYPE, TWTY_UINT16, px as u32) {
            return Err(("Rejected", format!("the source refused {mode}")));
        }
        if px != TWPT_BW {
            // TWAIN counts bit depth per sample, but some sources (Windows' WIA bridge among them)
            // count per pixel and list 24/48 for colour; there "8" quietly means grey.
            let offered = self.get(ICAP_BITDEPTH).map_or(Vec::new(), |c| c.values());
            let want = if px == TWPT_RGB && offered.contains(&(bits * 3)) { bits * 3 } else { bits };
            if !self.set(ICAP_BITDEPTH, TWTY_UINT16, want) && bits == 16 {
                return Err(("Rejected", "the source refused 16 bits per sample".into()));
            }
        }
        self.set(ICAP_PLANARCHUNKY, TWTY_UINT16, TWPC_CHUNKY as u32);
        self.set(ICAP_PIXELFLAVOR, TWTY_UINT16, TWPF_CHOCOLATE as u32);
        let f = Fix32::from_f32(dpi).bits();
        if !self.set(ICAP_XRESOLUTION, TWTY_FIX32, f) || !self.set(ICAP_YRESOLUTION, TWTY_FIX32, f) {
            return Err(("Rejected", format!("the source refused {dpi} dpi")));
        }
        if let Some([x, y, w, h]) = area {
            let mut l = ImageLayout { frame: Frame { left: Fix32::from_f32(x), top: Fix32::from_f32(y), right: Fix32::from_f32(x + w), bottom: Fix32::from_f32(y + h) }, document_number: 1, page_number: 1, frame_number: 1 };
            self.ds_call(DG_IMAGE, DAT_IMAGELAYOUT, MSG_SET, &mut l as *mut _ as *mut c_void);
        }
        let mut ui = UserInterface { show_ui: 0, modal_ui: 0, h_parent: self.hwnd };
        let rc = self.ds_call(DG_CONTROL, DAT_USERINTERFACE, MSG_ENABLEDS, &mut ui as *mut _ as *mut c_void);
        if rc != TWRC_SUCCESS && rc != TWRC_CHECKSTATUS {
            let why = self.status();
            return Err(("Rejected", format!("the source wouldn't start: {why}")));
        }
        self.enabled = true;
        let _ = writeln!(out, "P 0");
        let _ = out.flush();
        // Pump the hidden window's queue through the source until a page is ready.
        let start = Instant::now();
        loop {
            let mut msg: Msg = unsafe { std::mem::zeroed() };
            // SAFETY: plain Win32 message calls on this thread's queue.
            if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                let mut ev = Event { p_event: &mut msg as *mut _ as *mut c_void, message: 0 };
                let rc = self.ds_call(DG_CONTROL, DAT_EVENT, MSG_PROCESSEVENT, &mut ev as *mut _ as *mut c_void);
                if rc == TWRC_DSEVENT {
                    match ev.message {
                        MSG_XFERREADY => return self.transfer(dpi, fed, out),
                        MSG_CLOSEDSREQ | MSG_CLOSEDSOK => return Err(("Cancelled", "the scan was cancelled at the scanner".into())),
                        _ => {}
                    }
                } else {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            } else {
                if start.elapsed() > READY_WAIT {
                    return Err(("Unreachable", "the scanner never said the page was ready".into()));
                }
                unsafe { Sleep(10) };
            }
        }
    }

    /// States 6–7: every pending page in memory mode.
    fn transfer(&mut self, dpi: f32, fed: bool, out: &mut impl Write) -> Result<(), Fail> {
        let mut pages = 0;
        loop {
            let mut info = ImageInfo::default();
            if self.ds_call(DG_IMAGE, DAT_IMAGEINFO, MSG_GET, &mut info as *mut _ as *mut c_void) != TWRC_SUCCESS {
                let why = self.status();
                return Err(("Protocol", format!("no image information: {why}")));
            }
            let (w, len, bpp, spp) = (info.image_width.max(0) as usize, info.image_length, info.bits_per_pixel.max(1) as usize, info.samples_per_pixel.max(1) as usize);
            let bps = (bpp / spp).max(1);
            if w == 0 {
                return Err(("Protocol", "the source sent an image 0 pixels wide".into()));
            }
            let mut setup = SetupMemXfer::default();
            self.ds_call(DG_CONTROL, DAT_SETUPMEMXFER, MSG_GET, &mut setup as *mut _ as *mut c_void);
            let size = (setup.preferred.max(setup.min_buf_size).max(64 * 1024)).min(setup.max_buf_size.max(64 * 1024).max(setup.min_buf_size)) as usize;
            let mut buf = vec![0u8; size];
            let in_row = (w * bpp).div_ceil(8);
            let mut data: Vec<u8> = Vec::with_capacity(if len > 0 { in_row * len as usize } else { in_row * 1024 });
            let mut rows_done = 0usize;
            loop {
                let mut mx = ImageMemXfer {
                    compression: TWON_DONTCARE16,
                    bytes_per_row: TWON_DONTCARE32,
                    columns: TWON_DONTCARE32,
                    rows: TWON_DONTCARE32,
                    x_offset: TWON_DONTCARE32,
                    y_offset: TWON_DONTCARE32,
                    bytes_written: TWON_DONTCARE32,
                    memory: Memory { flags: TWMF_APPOWNS | TWMF_POINTER, length: size as u32, the_mem: buf.as_mut_ptr() as *mut c_void },
                };
                let rc = self.ds_call(DG_IMAGE, DAT_IMAGEMEMXFER, MSG_GET, &mut mx as *mut _ as *mut c_void);
                if rc == TWRC_SUCCESS || rc == TWRC_XFERDONE {
                    let (stride, rows, y0) = (mx.bytes_per_row as usize, mx.rows as usize, mx.y_offset as usize);
                    for r in 0..rows {
                        let y = y0 + r;
                        let need = (y + 1) * in_row;
                        if data.len() < need {
                            data.resize(need, 0);
                        }
                        let src = &buf[r * stride..r * stride + in_row.min(stride)];
                        data[y * in_row..y * in_row + src.len()].copy_from_slice(src);
                    }
                    rows_done = rows_done.max(y0 + rows);
                    if len > 0 {
                        let _ = writeln!(out, "P {:.3}", rows_done as f32 / len as f32);
                        let _ = out.flush();
                    }
                }
                match rc {
                    TWRC_SUCCESS => continue,
                    TWRC_XFERDONE => break,
                    TWRC_CANCEL => {
                        // A feeder with no paper ends the job this way (the WIA bridge does, even
                        // when its paper sensor says loaded): nothing has arrived yet.
                        if fed && pages == 0 && rows_done == 0 {
                            return Err(("NoDocument", "the scanner stopped before the first page: put the pages in the feeder".into()));
                        }
                        return Err(("Cancelled", "the scan was cancelled".into()));
                    }
                    _ => {
                        let why = self.status();
                        return Err(("Protocol", format!("the transfer failed: {why}")));
                    }
                }
            }
            let h = if len > 0 { len as usize } else { rows_done };
            data.resize(h * in_row, 0);
            // 1-bit: expand to 8-bit grey (chocolate: 0 is black).
            let (bits_out, samples) = if bpp == 1 {
                let mut g = Vec::with_capacity(w * h);
                for y in 0..h {
                    for x in 0..w {
                        let b = data[y * in_row + x / 8] >> (7 - x % 8) & 1;
                        g.push(if b == 1 { 255 } else { 0 });
                    }
                }
                (8, g)
            } else {
                (bps, data)
            };
            let res = info.x_resolution.to_f32();
            let _ = writeln!(out, "I {w} {h} {spp} {bits_out} {} {}", if res > 0.0 { res } else { dpi }, samples.len());
            let _ = out.write_all(&samples);
            let _ = out.flush();
            pages += 1;
            let mut pend = PendingXfers::default();
            self.ds_call(DG_CONTROL, DAT_PENDINGXFERS, MSG_ENDXFER, &mut pend as *mut _ as *mut c_void);
            if pend.count == 0 {
                return Ok(());
            }
        }
    }
}

impl Drop for Dsm {
    fn drop(&mut self) {
        if self.enabled {
            let mut pend = PendingXfers::default();
            self.ds_call(DG_CONTROL, DAT_PENDINGXFERS, MSG_RESET, &mut pend as *mut _ as *mut c_void);
            let mut ui = UserInterface { show_ui: 0, modal_ui: 0, h_parent: self.hwnd };
            self.ds_call(DG_CONTROL, DAT_USERINTERFACE, MSG_DISABLEDS, &mut ui as *mut _ as *mut c_void);
        }
        if let Some(mut id) = self.ds.take() {
            self.call(None, DG_CONTROL, DAT_IDENTITY, MSG_CLOSEDS, &mut id as *mut _ as *mut c_void);
        }
        let mut parent = self.hwnd;
        self.call(None, DG_CONTROL, DAT_PARENT, MSG_CLOSEDSM, &mut parent as *mut _ as *mut c_void);
        if !self.hwnd.is_null() {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}
