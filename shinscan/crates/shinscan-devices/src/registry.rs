//! Discovery across all backends, merging, per-device ranking and failover (DESIGN §5).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{Backend, Capabilities, Device, Error, ErrorKind, Found, Image16, Progress, Route, ScanRequest, Transport};

pub struct Registry {
    backends: Vec<Arc<dyn Backend>>,
    /// Routes that failed this session, per device identity: tried last next time.
    failed: Mutex<HashMap<String, Vec<Route>>>,
}

/// A finished scan and how it got there.
pub struct ScanOutcome {
    pub pages: Vec<Image16>,
    pub route: Route,
    /// Routes tried first that failed, with why.
    pub failovers: Vec<(Route, Error)>,
}

impl Registry {
    pub fn new(backends: Vec<Arc<dyn Backend>>) -> Registry {
        Registry { backends, failed: Mutex::new(HashMap::new()) }
    }

    /// Discovers through every backend in parallel, merges routes by identity and ranks them.
    pub fn discover(&self, timeout: Duration) -> Vec<Device> {
        let found: Vec<Found> = std::thread::scope(|s| {
            let handles: Vec<_> = self.backends.iter().map(|b| s.spawn(move || b.discover(timeout))).collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        merge(found)
    }

    fn backend(&self, t: Transport) -> Result<&Arc<dyn Backend>, Error> {
        self.backends.iter().find(|b| b.transport() == t).ok_or_else(|| Error::new(ErrorKind::Unreachable, format!("no {} backend", t.label())))
    }

    /// Routes in the order to try: ranked, with this session's failures last.
    pub fn routes(&self, device: &Device) -> Vec<Route> {
        let failed = self.failed.lock().unwrap();
        let bad = failed.get(&device.identity);
        let mut routes = device.routes.clone();
        routes.sort_by_key(|r| (bad.is_some_and(|b| b.contains(r)), r.transport));
        routes
    }

    fn note_failure(&self, device: &Device, route: &Route) {
        let mut failed = self.failed.lock().unwrap();
        let list = failed.entry(device.identity.clone()).or_default();
        if !list.contains(route) {
            list.push(route.clone());
        }
    }

    /// Capabilities through the first route that answers.
    pub fn capabilities(&self, device: &Device) -> Result<(Capabilities, Route), Error> {
        let mut last = Error::new(ErrorKind::Unreachable, "device has no routes");
        for route in self.routes(device) {
            match self.backend(route.transport).and_then(|b| b.open(&route)).and_then(|mut s| s.capabilities()) {
                Ok(c) => return Ok((c, route)),
                Err(e) if e.retry_elsewhere() => {
                    self.note_failure(device, &route);
                    last = e;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// The feeder's paper sensor through the first route that answers (`None`: can't tell).
    pub fn feeder_loaded(&self, device: &Device) -> Option<bool> {
        self.routes(device).into_iter().find_map(|route| self.backend(route.transport).and_then(|b| b.open(&route)).ok()?.feeder_loaded())
    }

    /// Scans through the best route, failing over to the next on errors another route may not
    /// have. Errors that would repeat anywhere (rejected settings, empty feeder, cancel) stop.
    pub fn scan(&self, device: &Device, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<ScanOutcome, Error> {
        let mut failovers = Vec::new();
        for route in self.routes(device) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            let result = self.backend(route.transport).and_then(|b| b.open(&route)).and_then(|mut s| s.scan(req, cancel, progress));
            match result {
                Ok(pages) => return Ok(ScanOutcome { pages, route, failovers }),
                Err(e) if e.retry_elsewhere() => {
                    self.note_failure(device, &route);
                    failovers.push((route, e));
                }
                Err(e) => return Err(e),
            }
        }
        Err(failovers.pop().map(|(_, e)| e).unwrap_or_else(|| Error::new(ErrorKind::Unreachable, "device has no routes")))
    }
}

/// Groups routes by identity; within a device, routes sort by transport rank.
fn merge(found: Vec<Found>) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    for f in found {
        match devices.iter_mut().find(|d| d.identity == f.identity) {
            Some(d) => {
                if !d.routes.contains(&f.route) {
                    d.routes.push(f.route);
                }
                if d.model.is_empty() {
                    d.model = f.model;
                }
                if d.make.is_empty() {
                    d.make = f.make;
                }
            }
            None => devices.push(Device { identity: f.identity, make: f.make, model: f.model, routes: vec![f.route] }),
        }
    }
    for d in &mut devices {
        d.routes.sort_by_key(|r| r.transport);
    }
    // Real devices first, the test scanner last.
    devices.sort_by_key(|d| (d.routes[0].transport == Transport::Synthetic, d.name()));
    devices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scanner;

    fn found(id: &str, t: Transport, addr: &str) -> Found {
        Found { identity: id.into(), make: "Acme".into(), model: "Scan 1".into(), route: Route { transport: t, address: addr.into() } }
    }

    #[test]
    fn merges_and_ranks_routes() {
        let d = merge(vec![found("uuid:1", Transport::Wia, "w"), found("uuid:1", Transport::EsclNetwork, "http://x"), found("uuid:2", Transport::Synthetic, "s")]);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].routes.iter().map(|r| r.transport).collect::<Vec<_>>(), [Transport::EsclNetwork, Transport::Wia]);
        assert_eq!(d[1].routes[0].transport, Transport::Synthetic);
    }

    /// A backend whose scanners always fail with `kind`, or succeed when `None`.
    struct Fake(Transport, Option<ErrorKind>);
    struct FakeScanner(Option<ErrorKind>);
    impl Backend for Fake {
        fn transport(&self) -> Transport {
            self.0
        }
        fn discover(&self, _: Duration) -> Vec<Found> {
            vec![found("uuid:1", self.0, "a")]
        }
        fn open(&self, _: &Route) -> Result<Box<dyn Scanner>, Error> {
            Ok(Box::new(FakeScanner(self.1.clone())))
        }
    }
    impl Scanner for FakeScanner {
        fn capabilities(&mut self) -> Result<Capabilities, Error> {
            Ok(Capabilities::default())
        }
        fn scan(&mut self, _: &ScanRequest, _: &AtomicBool, _: &mut dyn FnMut(Progress)) -> Result<Vec<Image16>, Error> {
            match &self.0 {
                Some(k) => Err(Error::new(k.clone(), "fake")),
                None => Ok(vec![Image16 { width: 1, height: 1, data: vec![0; 4], srgb: true }]),
            }
        }
    }

    fn req() -> ScanRequest {
        ScanRequest { source: crate::Source::Flatbed, resolution: 300, color_mode: crate::ColorMode::Color, bit_depth: 8, area_mm: None }
    }

    #[test]
    fn fails_over_and_remembers() {
        let reg = Registry::new(vec![Arc::new(Fake(Transport::EsclNetwork, Some(ErrorKind::Unreachable))), Arc::new(Fake(Transport::Wia, None))]);
        let dev = &reg.discover(Duration::from_millis(1))[0];
        let out = reg.scan(dev, &req(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(out.route.transport, Transport::Wia);
        assert_eq!(out.failovers.len(), 1);
        // The failed route is now tried last.
        assert_eq!(reg.routes(dev)[0].transport, Transport::Wia);
    }

    #[test]
    fn rejected_settings_do_not_fail_over() {
        let reg = Registry::new(vec![Arc::new(Fake(Transport::EsclNetwork, Some(ErrorKind::Rejected))), Arc::new(Fake(Transport::Wia, None))]);
        let dev = &reg.discover(Duration::from_millis(1))[0];
        let err = reg.scan(dev, &req(), &AtomicBool::new(false), &mut |_| {}).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Rejected);
    }
}

/// Lists what real discovery finds, with each device's routes and the feeder sensor:
/// `SHINSCAN_HW_DISCOVER=1 cargo test -p shinscan-devices -- --nocapture hardware_discovery`.
#[cfg(test)]
#[test]
fn hardware_discovery() {
    if std::env::var_os("SHINSCAN_HW_DISCOVER").is_none() {
        return;
    }
    let mut backends: Vec<std::sync::Arc<dyn Backend>> = vec![std::sync::Arc::new(crate::escl::EsclBackend::default())];
    #[cfg(windows)]
    backends.push(std::sync::Arc::new(crate::wia::WiaBackend));
    let reg = Registry::new(backends);
    for d in reg.discover(Duration::from_secs(4)) {
        eprintln!("DEVICE {} [{}]", d.name(), d.identity);
        for r in &d.routes {
            eprintln!("  route {:?} {}", r.transport, r.address);
        }
        match reg.capabilities(&d) {
            Ok((c, route)) => eprintln!("  caps via {:?}: {:?}", route.transport, c.sources.iter().map(|s| s.source.label()).collect::<Vec<_>>()),
            Err(e) => eprintln!("  caps failed: {e}"),
        }
        eprintln!("  feeder loaded: {:?}", reg.feeder_loaded(&d));
    }
}
