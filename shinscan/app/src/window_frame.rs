//! The main window's size and place, remembered between runs (DESIGN §7c).
//!
//! Backed by Rune's native [`rune::WindowPlacement`] (`App::on_placement`,
//! `App::window_placement`, `App::centered`), which handles multi-monitor visibility checks,
//! Win32 normal/restore rectangles while maximized, macOS mixed-DPI logical coordinates, and
//! Wayland size restoration without platform FFI in ShinScan.

use serde::{Deserialize, Serialize};

fn is_unset_scale(scale: &f64) -> bool {
    !(*scale > 0.0 && scale.is_finite())
}

/// Outer top-left in physical desktop pixels, content size in physical pixels, and window state.
///
/// Field names stay backwards-compatible with existing `prefs.json` files (`x`, `y`, `w`, `h`,
/// `maximized`); newer fields (`scale`, `full_screen`) default cleanly when absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub maximized: bool,
    #[serde(skip_serializing_if = "is_unset_scale")]
    pub scale: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub full_screen: bool,
}

/// CLI flags owned by ShinScan itself (e.g. Taskbar Jump List tasks) that must not be mistaken
/// for Rune headless tooling flags.
pub fn is_app_flag(arg: &str) -> bool {
    matches!(arg, "--scan" | "--open-earlier")
}

/// Whether this run is a headless check (`--snap`, `--script`, `--tree`…): those keep the
/// spec's window size, whatever a real run saved.
pub fn headless() -> bool {
    rune::is_headless()
        || std::env::args()
            .skip(1)
            .any(|a| a.starts_with("--") && !is_app_flag(&a))
}

/// Converts a live [`rune::WindowPlacement`] into a persisted [`Frame`], preserving `previous`
/// while minimized so minimizing a normal or maximized window never clobbers its saved frame.
pub fn from_placement(p: rune::WindowPlacement, previous: Option<Frame>) -> Option<Frame> {
    if p.minimized && previous.is_some() {
        return previous;
    }
    let ((x, y), (w, h)) = p.restore.unwrap_or((p.position, p.content_size));
    if w < 200 || h < 150 {
        return previous;
    }
    let scale = if p.scale > 0.0 && p.scale.is_finite() { p.scale } else { 1.0 };
    Some(Frame {
        x,
        y,
        w,
        h,
        maximized: p.maximized,
        scale,
        full_screen: p.full_screen,
    })
}

impl Frame {
    /// Converts a saved [`Frame`] back into a [`rune::WindowPlacement`] for
    /// [`rune::App::window_placement`]. Returns `None` for degenerate saved dimensions.
    pub fn to_placement(self) -> Option<rune::WindowPlacement> {
        if self.w < 200 || self.h < 150 {
            return None;
        }
        let scale = if self.scale > 0.0 && self.scale.is_finite() { self.scale } else { 0.0 };
        Some(rune::WindowPlacement {
            position: (self.x, self.y),
            content_position: (self.x, self.y),
            content_size: (self.w, self.h),
            scale,
            maximized: self.maximized,
            minimized: false,
            full_screen: self.full_screen,
            restore: None,
            display: None,
            work_area: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_normal_and_maximized_restore_placements() {
        let normal = rune::WindowPlacement {
            position: (120, 80),
            content_position: (128, 112),
            content_size: (1440, 900),
            scale: 1.5,
            maximized: false,
            minimized: false,
            full_screen: false,
            restore: None,
            display: None,
            work_area: None,
        };
        let frame = from_placement(normal, None).unwrap();
        assert_eq!(frame, Frame { x: 120, y: 80, w: 1440, h: 900, maximized: false, scale: 1.5, full_screen: false });
        let back = frame.to_placement().unwrap();
        assert_eq!(back.position, (120, 80));
        assert_eq!(back.content_size, (1440, 900));
        assert_eq!(back.scale, 1.5);
        assert!(!back.maximized && !back.minimized && !back.full_screen);

        // Maximized placement with a Win32 restore frame saves the restore bounds plus maximized=true.
        let maximized = rune::WindowPlacement {
            position: (-8, -8),
            content_position: (0, 0),
            content_size: (2560, 1400),
            scale: 1.25,
            maximized: true,
            minimized: false,
            full_screen: false,
            restore: Some(((120, 80), (1440, 900))),
            display: None,
            work_area: None,
        };
        let max_frame = from_placement(maximized, Some(frame)).unwrap();
        assert_eq!((max_frame.x, max_frame.y, max_frame.w, max_frame.h, max_frame.maximized), (120, 80, 1440, 900, true));

        // Minimizing does not overwrite the previously known maximized frame.
        let minimized = rune::WindowPlacement {
            position: (-32000, -32000),
            content_size: (0, 0),
            minimized: true,
            maximized: false,
            ..Default::default()
        };
        assert_eq!(from_placement(minimized, Some(max_frame)), Some(max_frame));
    }

    #[test]
    fn legacy_prefs_json_loads_without_new_fields() {
        let f: Frame = serde_json::from_str(r#"{"x":10,"y":20,"w":1500,"h":950,"maximized":true}"#).unwrap();
        assert_eq!((f.x, f.y, f.w, f.h, f.maximized, f.scale, f.full_screen), (10, 20, 1500, 950, true, 0.0, false));
        let p = f.to_placement().unwrap();
        assert_eq!((p.position, p.content_size, p.maximized, p.scale), ((10, 20), (1500, 950), true, 0.0));
        assert!(Frame { w: 100, h: 100, ..Default::default() }.to_placement().is_none());
    }
}
