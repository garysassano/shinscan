//! Driverless IPP-over-USB eSCL backend (`Transport::EsclUsb`).
//!
//! Modern Mopria / AirScan USB scanners expose standard eSCL endpoints over loopback HTTP/HTTPS
//! via OS USB-IPP daemons (`ipp-usb` on Linux, Apple AirScan USB on macOS, Windows USB IPP-over-USB):
//! 1. Loopback mDNS advertisements (`_uscan._tcp.local.` / `_uscans._tcp.local.` resolving to
//!    `127.0.0.1` or `::1`).
//! 2. Standard `ipp-usb` loopback ports (`http://127.0.0.1:60000/eSCL`..`60003`) probed in parallel
//!    with a fast 150 ms connect timeout so idle machines add negligible discovery latency.
//! 3. Optional `SHINSCAN_ESCL_USB_URLS` semicolon/comma-separated override for deterministic tests.

use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use crate::escl::{self, browse_loopback_escl, probe_escl_found};
use crate::{Backend, Error, Found, Route, Scanner, Transport};

/// Standard local ports bound by `ipp-usb` (one per attached USB MFP).
const IPP_USB_PORTS: [u16; 4] = [60000, 60001, 60002, 60003];

pub struct EsclUsbBackend {
    pub probe_ipp_usb: bool,
    pub mdns_loopback: bool,
}

impl Default for EsclUsbBackend {
    fn default() -> Self {
        Self { probe_ipp_usb: true, mdns_loopback: true }
    }
}

fn env_override_urls() -> Vec<String> {
    std::env::var("SHINSCAN_ESCL_USB_URLS")
        .ok()
        .map(|raw| {
            raw.split([';', ','])
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn tcp_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

impl Backend for EsclUsbBackend {
    fn transport(&self) -> Transport {
        Transport::EsclUsb
    }

    fn discover(&self, timeout: Duration) -> Vec<Found> {
        let mut candidates: Vec<(String, Option<String>, String)> = Vec::new();
        for url in env_override_urls() {
            candidates.push((url, None, String::new()));
        }
        if self.mdns_loopback {
            let mdns_budget = timeout.min(Duration::from_millis(800));
            candidates.extend(browse_loopback_escl(mdns_budget));
        }
        if self.probe_ipp_usb {
            let open_ports: Vec<u16> = std::thread::scope(|s| {
                let handles: Vec<_> = IPP_USB_PORTS.iter().map(|&p| s.spawn(move || tcp_port_open(p).then_some(p))).collect();
                handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
            });
            for port in open_ports {
                let base = format!("http://127.0.0.1:{port}/eSCL");
                if !candidates.iter().any(|(b, _, _)| *b == base) {
                    candidates.push((base, None, String::new()));
                }
            }
        }
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for (base, uuid, name) in candidates {
            if seen.contains(&base) {
                continue;
            }
            seen.push(base.clone());
            // Only surface USB endpoints that actually answer eSCL `ScannerCapabilities`,
            // so unrelated local services on port 60000 never appear as bogus scanners.
            if let Some(found) = probe_escl_found(&base, uuid, name, Transport::EsclUsb, true) {
                out.push(found);
            }
        }
        out
    }

    fn open(&self, route: &Route) -> Result<Box<dyn Scanner>, Error> {
        escl::open_escl_scanner(&route.address, Transport::EsclUsb)
    }
}
