//! ShinScan device layer (docs/DESIGN.md §5).
//!
//! Every backend sits behind [`Backend`] (discovery, opening a route) and [`Scanner`]
//! (capabilities, scanning). [`Registry`] discovers through all backends at once, merges routes
//! that reach the same physical device, ranks them per device, and fails over to the next
//! route when one breaks.

mod decode;
pub mod escl;
mod registry;
pub mod synthetic;
#[cfg(windows)]
pub mod wia;

use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub use decode::decode;
pub use registry::{Registry, ScanOutcome};
pub use shinscan_image::Image16;

/// How a route reaches a device. Declared in the default ranking order (§5): earlier is
/// preferred when a device has several routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Transport {
    /// Our own driver for the device family, over USB.
    Native,
    /// eSCL (AirScan/Mopria) over IPP-over-USB.
    EsclUsb,
    /// eSCL over the network.
    EsclNetwork,
    /// Windows Image Acquisition.
    Wia,
    /// Built-in test scanner: no hardware.
    Synthetic,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Transport::Native => "ShinScan driver",
            Transport::EsclUsb => "eSCL (USB)",
            Transport::EsclNetwork => "eSCL (network)",
            Transport::Wia => "WIA",
            Transport::Synthetic => "Test scanner",
        }
    }
}

/// One way to reach a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub transport: Transport,
    /// Backend-specific address: a URL for eSCL, an id for others.
    pub address: String,
}

/// A device as discovery reports it through one route.
#[derive(Clone, Debug)]
pub struct Found {
    /// Identity shared by every route to the same physical device: `uuid:…`, `usb:VID:PID:serial`,
    /// or the address when nothing better is known.
    pub identity: String,
    pub make: String,
    pub model: String,
    pub route: Route,
}

/// A physical device with all its routes, best first.
#[derive(Clone, Debug)]
pub struct Device {
    pub identity: String,
    pub make: String,
    pub model: String,
    pub routes: Vec<Route>,
}

impl Device {
    pub fn name(&self) -> String {
        if self.model.to_lowercase().starts_with(&self.make.to_lowercase()) || self.make.is_empty() {
            self.model.clone()
        } else {
            format!("{} {}", self.make, self.model)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Flatbed,
    Adf,
    AdfDuplex,
    /// Transparency unit / film holder.
    Film,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Flatbed => "Flatbed",
            Source::Adf => "Document feeder",
            Source::AdfDuplex => "Document feeder (duplex)",
            Source::Film => "Film / transparency",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorMode {
    Color,
    Gray,
    BlackWhite,
}

impl ColorMode {
    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Color => "Color",
            ColorMode::Gray => "Gray",
            ColorMode::BlackWhite => "Black & white",
        }
    }
}

/// What one input source can do.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceCaps {
    pub source: Source,
    /// Supported resolutions in dpi, ascending.
    pub resolutions: Vec<u32>,
    pub color_modes: Vec<ColorMode>,
    /// Bits per sample the device can deliver, ascending (8, 16).
    pub bit_depths: Vec<u8>,
    /// Scan area in millimetres (width, height).
    pub max_area_mm: (f32, f32),
    /// Delivers an infrared channel for dust cleaning.
    pub infrared: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capabilities {
    pub sources: Vec<SourceCaps>,
}

impl Capabilities {
    pub fn source(&self, s: Source) -> Option<&SourceCaps> {
        self.sources.iter().find(|c| c.source == s)
    }
}

/// What to scan.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanRequest {
    pub source: Source,
    pub resolution: u32,
    pub color_mode: ColorMode,
    pub bit_depth: u8,
    /// Area in millimetres `[x, y, w, h]`; `None` scans the whole source area.
    pub area_mm: Option<[f32; 4]>,
}

/// Progress reports from a running scan.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// Device accepted the job.
    Started,
    /// 0..1 when the backend knows.
    Fraction(f32),
    /// A page arrived (1-based).
    Page(usize),
    /// Rows of the page being scanned, as they arrive (backends that can stream).
    Rows(Strip),
}

/// Rows of a page as the scanner delivers them, top to bottom, for a live view. The finished
/// page still comes as a whole; strips are only a preview of it.
#[derive(Clone)]
pub struct Strip {
    /// Page number (1-based).
    pub page: usize,
    /// Full page size in pixels.
    pub width: u32,
    pub height: u32,
    /// Top image row of `rows`.
    pub y: u32,
    pub rows: std::sync::Arc<Image16>,
}

impl PartialEq for Strip {
    fn eq(&self, o: &Strip) -> bool {
        (self.page, self.width, self.height, self.y) == (o.page, o.width, o.height, o.y) && std::sync::Arc::ptr_eq(&self.rows, &o.rows)
    }
}

impl fmt::Debug for Strip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Strip(page {}, {}x{}, rows {}..{})", self.page, self.width, self.height, self.y, self.y + self.rows.height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Not reachable or not answering in time: try another route.
    Unreachable,
    /// The device is busy with another job.
    Busy,
    /// The device refused these settings.
    Rejected,
    /// The device answered something we couldn't understand.
    Protocol,
    /// The feeder is empty.
    NoDocument,
    /// The user cancelled.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error { kind, message: message.into() }
    }
    /// Whether another route to the same device may succeed.
    pub fn retry_elsewhere(&self) -> bool {
        matches!(self.kind, ErrorKind::Unreachable | ErrorKind::Protocol | ErrorKind::Busy)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Error {}

/// One kind of route to scanners.
pub trait Backend: Send + Sync {
    fn transport(&self) -> Transport;
    /// Devices reachable through this backend; may block up to `timeout`.
    fn discover(&self, timeout: Duration) -> Vec<Found>;
    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error>;
}

/// An open connection to a device.
pub trait Scanner: Send {
    fn capabilities(&mut self) -> Result<Capabilities, Error>;
    /// Scans every page the source yields (one for a flatbed). Checks `cancel` between steps.
    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<Image16>, Error>;
    /// Whether the feeder holds paper, from its sensor; `None` when the device can't tell.
    fn feeder_loaded(&mut self) -> Option<bool> {
        None
    }
}

/// Pixels for an area at a resolution.
pub fn pixels(area_mm: (f32, f32), dpi: u32) -> (u32, u32) {
    let px = |mm: f32| ((mm / 25.4 * dpi as f32).round() as u32).max(1);
    (px(area_mm.0), px(area_mm.1))
}
