//! Discovery across all backends, merging, per-device ranking and failover (DESIGN §5).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{Backend, Capabilities, Device, Error, ErrorKind, Found, Image16, Progress, Route, ScanRequest, SourceFacts, Transport};

pub struct Registry {
    backends: Vec<Arc<dyn Backend>>,
    /// Routes that failed, per device identity, with when (Unix seconds): tried last until one
    /// works again. Kept across runs through [`Registry::failures`] / [`Registry::remember`].
    failed: Mutex<HashMap<String, Vec<(Route, u64)>>>,
    /// What each route said it can do, this session (DESIGN §5: requests filter routes).
    route_caps: Mutex<HashMap<Route, Capabilities>>,
}

/// A route that failed, as saved between runs.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteFailure {
    pub identity: String,
    pub route: Route,
    /// Unix seconds.
    pub at: u64,
}

/// How long a remembered failure keeps a route last: two weeks (a network scanner that was
/// off, or a driver since fixed, gets its turn again).
pub const FAILURE_KEPT_SECS: u64 = 14 * 24 * 3600;

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A finished scan and how it got there.
pub struct ScanOutcome {
    pub pages: Vec<Image16>,
    /// Per-page delivered source metadata (aligned 1:1 with `pages`).
    pub page_meta: Vec<SourceFacts>,
    pub route: Route,
    /// Routes tried first that failed, with why.
    pub failovers: Vec<(Route, Error)>,
}

impl Registry {
    pub fn new(backends: Vec<Arc<dyn Backend>>) -> Registry {
        Registry { backends, failed: Mutex::new(HashMap::new()), route_caps: Mutex::new(HashMap::new()) }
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

    /// Routes in the order to try: ranked, with failed routes last.
    pub fn routes(&self, device: &Device) -> Vec<Route> {
        let bad = self.failed_routes(device);
        let mut routes = device.routes.clone();
        routes.sort_by_key(|r| (bad.contains(r), r.transport));
        routes
    }

    fn failed_routes(&self, device: &Device) -> Vec<Route> {
        self.failed.lock().unwrap().get(&device.identity).map_or(Vec::new(), |l| l.iter().map(|(r, _)| r.clone()).collect())
    }

    fn note_failure(&self, device: &Device, route: &Route) {
        let mut failed = self.failed.lock().unwrap();
        let list = failed.entry(device.identity.clone()).or_default();
        list.retain(|(r, _)| r != route);
        list.push((route.clone(), now_secs()));
    }

    /// A route that scanned is trusted again.
    fn note_success(&self, device: &Device, route: &Route) {
        let mut failed = self.failed.lock().unwrap();
        if let Some(list) = failed.get_mut(&device.identity) {
            list.retain(|(r, _)| r != route);
            if list.is_empty() {
                failed.remove(&device.identity);
            }
        }
    }

    /// Every failure still remembered, oldest device first, to save.
    pub fn failures(&self) -> Vec<RouteFailure> {
        let failed = self.failed.lock().unwrap();
        let mut out: Vec<RouteFailure> = failed.iter().flat_map(|(id, l)| l.iter().map(|(r, at)| RouteFailure { identity: id.clone(), route: r.clone(), at: *at })).collect();
        out.sort_by(|a, b| (&a.identity, a.route.transport, a.at).cmp(&(&b.identity, b.route.transport, b.at)));
        out
    }

    /// Takes back saved failures (from an earlier run); those older than
    /// [`FAILURE_KEPT_SECS`] are forgotten.
    pub fn remember(&self, list: impl IntoIterator<Item = RouteFailure>) {
        let now = now_secs();
        let mut failed = self.failed.lock().unwrap();
        for f in list.into_iter().filter(|f| now.saturating_sub(f.at) < FAILURE_KEPT_SECS) {
            let l = failed.entry(f.identity).or_default();
            if !l.iter().any(|(r, _)| *r == f.route) {
                l.push((f.route, f.at));
            }
        }
    }

    /// What the device can do through any of its routes (the union), and the best route that
    /// answered. Every route is asked once per session (one at a time: several routes often reach
    /// the same hardware); routes that already failed this session are skipped once one answers.
    pub fn capabilities(&self, device: &Device) -> Result<(Capabilities, Route), Error> {
        let mut last = Error::new(ErrorKind::Unreachable, "device has no routes");
        let mut answered: Vec<(Route, Capabilities)> = Vec::new();
        let failed = self.failed_routes(device);
        for route in self.routes(device) {
            if !answered.is_empty() && failed.contains(&route) {
                continue;
            }
            if let Some(c) = self.route_caps.lock().unwrap().get(&route).cloned() {
                answered.push((route, c));
                continue;
            }
            match self.backend(route.transport).and_then(|b| b.open(&route)).and_then(|mut s| s.capabilities()) {
                Ok(c) => {
                    self.route_caps.lock().unwrap().insert(route.clone(), c.clone());
                    answered.push((route, c));
                }
                Err(e) => {
                    if e.retry_elsewhere() {
                        self.note_failure(device, &route);
                    }
                    last = e;
                }
            }
        }
        let Some((best, _)) = answered.first().cloned() else { return Err(last) };
        Ok((Capabilities::union(answered.iter().map(|(_, c)| c)), best))
    }

    /// Routes to try for `req`: those known to handle it, then those never asked; routes whose
    /// capabilities rule it out are left out. When nothing is known to fit, every route is tried.
    pub fn routes_for(&self, device: &Device, req: &ScanRequest) -> Vec<Route> {
        let all = self.routes(device);
        let caps = self.route_caps.lock().unwrap();
        let (mut fit, mut unknown) = (Vec::new(), Vec::new());
        for r in &all {
            match caps.get(r) {
                Some(c) if c.allows(req) => fit.push(r.clone()),
                Some(_) => {}
                None => unknown.push(r.clone()),
            }
        }
        fit.extend(unknown);
        if fit.is_empty() { all } else { fit }
    }

    /// The feeder's paper sensor through the first route that answers (`None`: can't tell).
    pub fn feeder_loaded(&self, device: &Device) -> Option<bool> {
        self.routes(device).into_iter().find_map(|route| self.backend(route.transport).and_then(|b| b.open(&route)).ok()?.feeder_loaded())
    }

    /// Scans through the best route, failing over to the next on errors another route may not
    /// have. Errors that would repeat anywhere (rejected settings, empty feeder, cancel) stop.
    pub fn scan(&self, device: &Device, req: &ScanRequest, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<ScanOutcome, Error> {
        let mut failovers = Vec::new();
        for route in self.routes_for(device, req) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
            }
            let result = self.backend(route.transport).and_then(|b| b.open(&route)).and_then(|mut s| s.scan_with_meta(req, cancel, progress));
            match result {
                Ok(items) => {
                    self.note_success(device, &route);
                    let (pages, page_meta): (Vec<_>, Vec<_>) = items.into_iter().unzip();
                    return Ok(ScanOutcome { pages, page_meta, route, failovers });
                }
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
    // TWAIN names a source, not a device: join it to the device whose model it names
    // ("HP OfficeJet 5200 TWAIN" joins the eSCL "OfficeJet 5200 series" when the words agree).
    let mut i = 0;
    while i < devices.len() {
        let target = devices[i].identity.starts_with("twain:").then(|| {
            let words = words(&devices[i].model);
            devices.iter().position(|d| {
                let m = self::words(&d.model);
                !d.identity.starts_with("twain:") && !m.is_empty() && m.iter().filter(|w| *w != "series").all(|w| words.contains(w))
            })
        });
        if let Some(Some(t)) = target {
            let twain = devices.remove(i);
            let t = if t > i { t - 1 } else { t };
            devices[t].routes.extend(twain.routes);
        } else {
            i += 1;
        }
    }
    for d in &mut devices {
        d.routes.sort_by_key(|r| r.transport);
    }
    // Real devices first, the test scanner last.
    devices.sort_by_key(|d| (d.routes[0].transport == Transport::Synthetic, d.name()));
    devices
}

/// Lower-case words of a model name, letters and digits only.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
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

    #[test]
    fn a_twain_source_joins_the_device_it_names() {
        let mut t = found("twain:HP OfficeJet 5200 TWAIN", Transport::Twain, "64|HP OfficeJet 5200 TWAIN");
        t.model = "HP OfficeJet 5200 TWAIN".into();
        let mut e = found("uuid:1", Transport::EsclNetwork, "http://x");
        e.model = "OfficeJet 5200 series".into();
        let mut other = found("twain:Canon LiDE 400", Transport::Twain, "32|Canon LiDE 400");
        other.model = "CanoScan LiDE 400".into();
        let d = merge(vec![t, e, other]);
        assert_eq!(d.len(), 2);
        let hp = d.iter().find(|d| d.identity == "uuid:1").unwrap();
        assert_eq!(hp.routes.iter().map(|r| r.transport).collect::<Vec<_>>(), [Transport::EsclNetwork, Transport::Twain]);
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
    /// A backend that works and can do `bits` per sample at 300 dpi.
    struct Depth(Transport, Vec<u8>);
    impl Backend for Depth {
        fn transport(&self) -> Transport {
            self.0
        }
        fn discover(&self, _: Duration) -> Vec<Found> {
            vec![found("uuid:1", self.0, "a")]
        }
        fn open(&self, _: &Route) -> Result<Box<dyn Scanner>, Error> {
            let sc = crate::SourceCaps { source: crate::Source::Flatbed, resolutions: vec![300], color_modes: vec![crate::ColorMode::Color], bit_depths: self.1.clone(), max_area_mm: (216.0, 297.0), infrared: false, profiles: Vec::new() };
            Ok(Box::new(DepthScanner(Capabilities { sources: vec![sc] })))
        }
    }
    struct DepthScanner(Capabilities);
    impl Scanner for DepthScanner {
        fn capabilities(&mut self) -> Result<Capabilities, Error> {
            Ok(self.0.clone())
        }
        fn scan(&mut self, req: &ScanRequest, _: &AtomicBool, _: &mut dyn FnMut(Progress)) -> Result<Vec<Image16>, Error> {
            assert!(self.0.allows(req), "a route that can't do the request was tried");
            Ok(vec![Image16 { width: 1, height: 1, data: vec![0; 4], srgb: true }])
        }
    }

    #[test]
    fn requests_skip_routes_that_cannot_do_them() {
        let reg = Registry::new(vec![Arc::new(Depth(Transport::EsclNetwork, vec![8])), Arc::new(Depth(Transport::Wia, vec![8, 16]))]);
        let dev = &reg.discover(Duration::from_millis(1))[0];
        // Before capabilities are known, every route is a candidate.
        assert_eq!(reg.routes_for(dev, &req()).len(), 2);
        let (caps, best) = reg.capabilities(dev).unwrap();
        assert_eq!(best.transport, Transport::EsclNetwork);
        assert_eq!(caps.sources[0].bit_depths, [8, 16], "the union offers 16-bit");
        let deep = ScanRequest { bit_depth: 16, ..req() };
        let out = reg.scan(dev, &deep, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(out.route.transport, Transport::Wia);
        assert!(out.failovers.is_empty(), "eSCL was skipped, not tried");
        // 8-bit still takes the best route.
        assert_eq!(reg.scan(dev, &req(), &AtomicBool::new(false), &mut |_| {}).unwrap().route.transport, Transport::EsclNetwork);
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
    fn failures_carry_over_to_the_next_run_until_they_expire_or_the_route_works() {
        let backends = || -> Vec<Arc<dyn Backend>> { vec![Arc::new(Fake(Transport::EsclNetwork, Some(ErrorKind::Unreachable))), Arc::new(Fake(Transport::Wia, None))] };
        let first = Registry::new(backends());
        let dev = first.discover(Duration::from_millis(1))[0].clone();
        first.scan(&dev, &req(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        let saved = first.failures();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].route.transport, Transport::EsclNetwork);
        // The next run starts with eSCL last, so the first scan doesn't wait for it to time out.
        let next = Registry::new(backends());
        next.remember(saved.clone());
        assert_eq!(next.routes(&dev)[0].transport, Transport::Wia);
        let out = next.scan(&dev, &req(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(out.failovers.is_empty() && out.route.transport == Transport::Wia);
        // An old failure is forgotten.
        let later = Registry::new(backends());
        later.remember(saved.iter().map(|f| RouteFailure { at: f.at - FAILURE_KEPT_SECS - 1, ..f.clone() }));
        assert_eq!(later.routes(&dev)[0].transport, Transport::EsclNetwork);
        // A route that scans again is trusted again.
        let ok = Registry::new(vec![Arc::new(Fake(Transport::EsclNetwork, None)), Arc::new(Fake(Transport::Wia, None))]);
        ok.remember(saved);
        assert_eq!(ok.routes(&dev)[0].transport, Transport::Wia);
        ok.note_success(&dev, &dev.routes.iter().find(|r| r.transport == Transport::EsclNetwork).unwrap().clone());
        assert!(ok.failures().is_empty());
        assert_eq!(ok.routes(&dev)[0].transport, Transport::EsclNetwork);
        assert!(Transport::ALL.iter().all(|t| Transport::from_key(t.key()) == Some(*t)));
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
    {
        backends.push(std::sync::Arc::new(crate::twain::TwainBackend));
        backends.push(std::sync::Arc::new(crate::wia::WiaBackend));
    }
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
