//! The built-in test scanner: no hardware. A flatbed that scans a reflective test print and a
//! film unit that scans a colour negative, at any supported resolution, with simulated progress.
//! It lets every part of the app run and be tested without a device.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use shinscan_image::{Image16, NativeImage, synthetic_negative, synthetic_print};

use crate::{Backend, Capabilities, ColorMode, DeliveredPage, Error, ErrorKind, Found, PageSide, Progress, Route, ScanRequest, Scanner, Source, SourceCaps, SourceColorModel, SourceFacts, Transport, pixels};

const ADDRESS: &str = "shinscan-test-scanner";

/// `delay` slows each scan down to look like a real device (zero in tests).
pub struct SyntheticBackend {
    pub delay: Duration,
}

impl Default for SyntheticBackend {
    fn default() -> Self {
        SyntheticBackend { delay: Duration::from_millis(900) }
    }
}

impl Backend for SyntheticBackend {
    fn transport(&self) -> Transport {
        Transport::Synthetic
    }
    fn discover(&self, _: Duration) -> Vec<Found> {
        vec![Found {
            identity: format!("test:{ADDRESS}"),
            make: "ShinScan".into(),
            model: "Test Scanner".into(),
            route: Route { transport: Transport::Synthetic, address: ADDRESS.into() },
        }]
    }
    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        if route.address != ADDRESS {
            return Err(Error::new(ErrorKind::Unreachable, format!("no test scanner at {}", route.address)));
        }
        Ok(Box::new(Synthetic { delay: self.delay }))
    }
}

struct Synthetic {
    delay: Duration,
}

pub fn capabilities() -> Capabilities {
    Capabilities {
        sources: vec![
            SourceCaps {
                source: Source::Flatbed,
                resolutions: vec![75, 100, 150, 200, 300, 400, 600, 1200],
                color_modes: vec![ColorMode::Color, ColorMode::Gray],
                bit_depths: vec![8, 16],
                max_area_mm: (216.0, 297.0),
                infrared: false,
                profiles: Vec::new(),
            },
            SourceCaps {
                source: Source::Film,
                resolutions: vec![300, 600, 1200, 2400, 3600],
                color_modes: vec![ColorMode::Color],
                bit_depths: vec![8, 16],
                max_area_mm: (36.0, 24.0),
                infrared: false,
                profiles: Vec::new(),
            },
        ],
    }
}

impl Scanner for Synthetic {
    fn capabilities(&mut self) -> Result<Capabilities, Error> {
        Ok(capabilities())
    }

    fn scan(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<NativeImage>, Error> {
        let caps = capabilities();
        let sc = caps.source(req.source).ok_or_else(|| Error::new(ErrorKind::Rejected, format!("no {} on the test scanner", req.source.label())))?;
        if !sc.resolutions.contains(&req.resolution) {
            return Err(Error::new(ErrorKind::Rejected, format!("{} dpi not supported", req.resolution)));
        }
        let area = req.area_mm.map(|a| (a[2].min(sc.max_area_mm.0), a[3].min(sc.max_area_mm.1))).unwrap_or(sc.max_area_mm);
        let (w, h) = pixels(area, req.resolution);
        if w as u64 * h as u64 > 400_000_000 {
            return Err(Error::new(ErrorKind::Rejected, "area too large for the test scanner"));
        }
        progress(Progress::Started);
        // SHINSCAN_TEST_GLASS=photos: three small prints on the glass (for multi-crop).
        // `card` and `cards`: one ID card lying on its side, or two.
        let glass = std::env::var("SHINSCAN_TEST_GLASS").unwrap_or_default();
        let mut img = match req.source {
            Source::Film => synthetic_negative(w, h),
            _ if glass == "photos" => shinscan_image::synthetic_photos(w, h, req.resolution as f32),
            _ if glass == "card" || glass == "cards" => shinscan_image::synthetic_cards(w, h, req.resolution as f32, glass == "cards"),
            _ => synthetic_print(w, h),
        };
        if req.color_mode == ColorMode::Gray {
            for px in img.data.chunks_mut(4) {
                let g = ((px[0] as u32 * 2126 + px[1] as u32 * 7152 + px[2] as u32 * 722) / 10000) as u16;
                px[..3].fill(g);
            }
        }
        if req.bit_depth == 8 {
            for v in img.data.iter_mut() {
                *v = (*v / 257) * 257;
            }
        }
        // Deliver it in strips over the scan time, like a real scanner's moving head.
        let steps = 10u32;
        let row = img.width as usize * 4;
        for i in 0..steps {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            std::thread::sleep(self.delay / steps);
            let (y0, y1) = (img.height * i / steps, img.height * (i + 1) / steps);
            let rows = Image16 { width: img.width, height: y1 - y0, data: img.data[y0 as usize * row..y1 as usize * row].to_vec(), srgb: img.srgb };
            progress(Progress::Rows(crate::Strip { page: 1, width: img.width, height: img.height, y: y0, rows: std::sync::Arc::new(rows) }));
            progress(Progress::Fraction((i + 1) as f32 / steps as f32));
        }
        progress(Progress::Page(1));
        Ok(vec![NativeImage::compact(&img)])
    }

    fn scan_with_meta(&mut self, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<Vec<(NativeImage, SourceFacts)>, Error> {
        let mut out = Vec::new();
        let route = Route { transport: Transport::Synthetic, address: ADDRESS.into() };
        self.scan_incremental(0, &route, req, cancel, progress, &mut |p| {
            out.push((p.image, p.meta));
            Ok(())
        })?;
        Ok(out)
    }

    fn scan_incremental(
        &mut self,
        job_id: u64,
        route: &Route,
        req: &ScanRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
        on_page: &mut dyn FnMut(DeliveredPage) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let pages = self.scan(req, cancel, progress)?;
        let color = match req.color_mode {
            ColorMode::Color => SourceColorModel::Rgb,
            ColorMode::Gray => SourceColorModel::Gray,
            ColorMode::BlackWhite => SourceColorModel::BlackWhite,
        };
        let bits = if req.color_mode == ColorMode::BlackWhite { 1 } else { req.bit_depth };
        let mut delivered = 0usize;
        for (idx, image) in pages.into_iter().enumerate() {
            let sequence = idx + 1;
            let meta = SourceFacts::confirmed(req.resolution as f32, bits, color, Transport::Synthetic.label());
            on_page(DeliveredPage {
                job_id,
                sequence,
                side: PageSide::for_request(req.source, sequence),
                route: route.clone(),
                image,
                meta,
            })?;
            delivered += 1;
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_film_at_resolution() {
        let b = SyntheticBackend { delay: Duration::ZERO };
        let found = b.discover(Duration::ZERO);
        let mut s = b.open(&found[0].route).unwrap();
        let req = ScanRequest { source: Source::Film, resolution: 600, color_mode: ColorMode::Color, bit_depth: 16, area_mm: None };
        let mut events = Vec::new();
        let pages = s.scan(&req, &AtomicBool::new(false), &mut |p| events.push(p)).unwrap();
        assert_eq!(pages[0].size(), (850, 567));
        assert_eq!(events.first(), Some(&Progress::Started));
        assert_eq!(events.last(), Some(&Progress::Page(1)));
    }

    #[test]
    fn strips_rebuild_the_page_exactly() {
        let b = SyntheticBackend { delay: Duration::ZERO };
        let mut s = b.open(&b.discover(Duration::ZERO)[0].route).unwrap();
        let req = ScanRequest { source: Source::Flatbed, resolution: 75, color_mode: ColorMode::Color, bit_depth: 16, area_mm: None };
        let mut strips = Vec::new();
        let pages = s.scan(&req, &AtomicBool::new(false), &mut |p| if let Progress::Rows(st) = p { strips.push(st) }).unwrap();
        assert!(strips.len() > 1);
        let mut data = Vec::new();
        let mut next = 0;
        for st in &strips {
            assert_eq!((st.y, st.width, st.height), (next, pages[0].width, pages[0].height));
            next += st.rows.height;
            data.extend_from_slice(&st.rows.data);
        }
        assert!(data == pages[0].to_rgba16().unwrap().data, "strips differ from the page");
    }

    #[test]
    fn rejects_unsupported_resolution() {
        let mut s = SyntheticBackend { delay: Duration::ZERO }.open(&Route { transport: Transport::Synthetic, address: ADDRESS.into() }).unwrap();
        let req = ScanRequest { source: Source::Flatbed, resolution: 333, color_mode: ColorMode::Color, bit_depth: 8, area_mm: None };
        assert_eq!(s.scan(&req, &AtomicBool::new(false), &mut |_| {}).err().unwrap().kind, ErrorKind::Rejected);
    }
}
