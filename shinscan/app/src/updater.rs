//! Self-updater integration powered by `rune-update`.
//!
//! Uses `GitHubReleasesFeed` against `garysassano/shinscan` with optional Ed25519 manifest
//! verification, streaming `.tar.zst` / `rnpatch-v1` delta updates, and `App::on_quit_request`
//! consent handoff so an update never interrupts an active scan or export.
//!
//! Strictly suppressed in headless, demo (`SHINSCAN_DEMO`), scratch-root (`RUNE_DIRS_ROOT` /
//! `RUNE_PREFS_DIR`), or `SHINSCAN_NO_UPDATE=1` runs so tests, snapshots, and CI never perform
//! background network calls.

use std::sync::Arc;
use std::time::Duration;

use rune_update::config::UpdaterConfig;
use rune_update::feed::GitHubReleasesFeed;
use rune_update::machine::View;
use rune_update::platform::PlatformBuilder;
use rune_update::policy::{self, StartInputs};
use rune_update::service::{QuitDecision, UpdaterService};
use rune_update::trust::{SignatureMode, TrustPolicy};

/// GitHub repository owning ShinScan releases.
pub(crate) const REPO_OWNER: &str = "garysassano";
pub(crate) const REPO_NAME: &str = "shinscan";

/// Optional compile-time Ed25519 verification public key (hex or base64, key id `"shinscan-release"`).
const EMBEDDED_PUBKEY: Option<&str> = option_env!("SHINSCAN_UPDATE_PUBKEY");

fn parse_hex_pubkey(raw: &str) -> Option<[u8; 32]> {
    let s = raw.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Builds ShinScan's [`UpdaterConfig`].
pub(crate) fn build_config() -> UpdaterConfig {
    let mut cfg = UpdaterConfig::new("ShinScan", env!("CARGO_PKG_VERSION"));
    cfg.app_slug = "shinscan".to_owned();
    cfg.bundle_id = "app.shinscan".to_owned();
    cfg.helper_prefix = "shinscan-update-helper-".to_owned();
    cfg.sweep_helper_prefixes = vec!["shinscan-update-helper-".to_owned(), "rune-update-helper-".to_owned()];
    cfg.gui_exe_names = vec!["ShinScan.exe".to_owned(), "shinscan".to_owned()];
    cfg.excluded_sibling_binaries = vec!["shinscan-twain.exe".to_owned(), "shinscan-twain32.exe".to_owned()];
    cfg.auto_check = true;
    cfg.auto_install_on_ready = false;
    cfg.install_on_quit = false;
    cfg.initial_delay = Duration::from_secs(20);
    cfg.check_interval = Duration::from_secs(6 * 3600);
    cfg.resume_downloads = true;
    cfg.user_agent = Some(format!("ShinScan/{}", env!("CARGO_PKG_VERSION")));
    let mut trust = TrustPolicy::default();
    if let Some(key) = EMBEDDED_PUBKEY
        .map(str::to_owned)
        .or_else(|| std::env::var("SHINSCAN_UPDATE_PUBKEY").ok())
        .and_then(|raw| parse_hex_pubkey(&raw))
    {
        trust.ed25519_public_keys = vec![key];
        trust.signature_mode = SignatureMode::Required;
    } else {
        trust.signature_mode = SignatureMode::WhenPresent;
    }
    cfg.trust = trust;
    cfg
}

/// Evaluates whether the background updater is permitted in this process.
pub(crate) fn is_enabled_for_process(headless: bool, demo: bool) -> bool {
    if demo || std::env::var_os("SHINSCAN_NO_UPDATE").is_some() || std::env::var_os("RUNE_PREFS_DIR").is_some() {
        return false;
    }
    let rooted = std::env::var_os("RUNE_DIRS_ROOT").is_some();
    let harness_writes = std::env::args_os().any(|a| a == "--harness-writes");
    let opt_in = policy::opt_in_active(
        cfg!(debug_assertions),
        false,
        std::env::var("SHINSCAN_UPDATE_FEED").ok().as_deref(),
        None,
        std::env::var("SHINSCAN_ALLOW_HARNESS_UPDATES").ok().as_deref(),
    );
    policy::decide(StartInputs { headless, rooted, harness_writes, opt_in }).allowed()
}

/// Builds the GitHub Releases update feed.
pub(crate) fn build_feed() -> Arc<GitHubReleasesFeed> {
    Arc::new(GitHubReleasesFeed::rest_api(REPO_OWNER, REPO_NAME).with_asset_name("latest.json"))
}

/// App-level self-updater state stored inside [`crate::State`].
pub(crate) struct UpdaterState {
    service: Option<UpdaterService>,
    enabled: bool,
    pub(crate) view: View,
    pub(crate) ready_version: Option<String>,
    pub(crate) last_error: Option<String>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            service: None,
            enabled: false,
            view: View::Disabled,
            ready_version: None,
            last_error: None,
        }
    }
}

impl UpdaterState {
    /// Starts the off-UI updater service when process policy permits.
    pub(crate) fn init(&mut self, headless: bool, demo: bool, wake: impl Fn() + Send + Sync + 'static) {
        self.enabled = is_enabled_for_process(headless, demo);
        if !self.enabled {
            self.view = View::Disabled;
            return;
        }
        let cfg = build_config();
        let cfg_for_make = cfg.clone();
        let make = Box::new(move || {
            let exe = std::env::current_exe().ok()?;
            PlatformBuilder::new(exe, cfg_for_make)
                .feed(build_feed())
                .build()
        });
        let waker: rune::Waker = Arc::new(wake);
        let quit_requester = Arc::new(|_attempt, reply: Box<dyn FnOnce(QuitDecision) + Send>| {
            reply(QuitDecision::Approved);
        });
        self.service = Some(UpdaterService::start(
            &cfg,
            make,
            None,
            None,
            Some(quit_requester),
            Some(waker),
        ));
        self.view = View::Starting;
    }

    /// Polls updater state transitions; returns `true` if visible state changed.
    pub(crate) fn poll(&mut self) -> bool {
        let Some(svc) = self.service.as_mut() else { return false };
        let changed = svc.poll();
        if let Some(err) = svc.take_apply_error() {
            self.last_error = Some(err);
        }
        if changed {
            let snap = svc.snapshot();
            self.view = snap.state.clone();
            self.ready_version = match &self.view {
                View::Ready(v) | View::Installed(v) | View::DownloadRequired(v) => Some(v.clone()),
                _ => None,
            };
            if let View::Error(msg) = &self.view {
                self.last_error = Some(msg.clone());
            } else {
                self.last_error = None;
            }
        }
        changed
    }

    /// Triggers an explicit check for updates from Settings → About or Command Palette.
    pub(crate) fn check_now(&mut self) -> bool {
        if let Some(svc) = self.service.as_mut() {
            self.last_error = None;
            let _ = svc.check();
            self.view = View::Checking;
            true
        } else {
            false
        }
    }

    /// Starts installing a staged update, refusing to run while scans or exports are active.
    pub(crate) fn install_now(&mut self, busy_saving: bool) -> Result<(), &'static str> {
        if busy_saving {
            return Err("Finish active scans and exports before restarting to update.");
        }
        let Some(svc) = self.service.as_mut() else {
            return Err("Automatic updates are not active in this build.");
        };
        let _ = svc.install();
        Ok(())
    }

    pub(crate) fn can_check(&self) -> bool {
        self.service.is_some() && !matches!(self.view, View::Checking | View::Downloading(_) | View::Installing(_) | View::Disabled)
    }

    pub(crate) fn can_install(&self) -> bool {
        self.service.is_some() && matches!(self.view, View::Ready(_) | View::Installed(_) | View::DownloadRequired(_))
    }

    /// Concise human-readable status line for Settings → About.
    pub(crate) fn status_label(&self) -> String {
        match &self.view {
            View::Disabled => "Manual download from GitHub Releases".into(),
            View::Starting | View::Idle => "Ready to check".into(),
            View::Checking => "Checking for updates…".into(),
            View::Downloading(v) => format!("Downloading ShinScan {v}…"),
            View::UpToDate => "Up to date".into(),
            View::Ready(v) => format!("ShinScan {v} ready to install"),
            View::Installed(v) => format!("ShinScan {v} staged — restart to apply"),
            View::DownloadRequired(v) => format!("ShinScan {v} available on GitHub"),
            View::Installing(v) => format!("Installing ShinScan {v}…"),
            View::Error(msg) => format!("Update check failed: {msg}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_config_and_suppression_policy() {
        let cfg = build_config();
        assert_eq!(cfg.app_name, "ShinScan");
        assert_eq!(cfg.bundle_id, "app.shinscan");
        assert_eq!(cfg.current_version, env!("CARGO_PKG_VERSION"));
        assert!(cfg.excluded_sibling_binaries.iter().any(|b| b == "shinscan-twain.exe"));

        // Headless and demo sessions MUST suppress background updates.
        assert!(!is_enabled_for_process(true, false));
        assert!(!is_enabled_for_process(false, true));
        assert!(!is_enabled_for_process(true, true));
    }

    #[test]
    fn install_guard_refuses_while_scans_or_exports_are_pending() {
        let mut st = UpdaterState::default();
        assert!(st.install_now(true).is_err());
        assert_eq!(st.status_label(), "Manual download from GitHub Releases");
    }
}
