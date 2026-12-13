//! The six workspaces of the top bar: Scan, Identify, Crop and rotate, Clean up,
//! Light and color, and Page layout. `State::panel_tab` is an index into [`ALL`].

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub name: &'static str,
    pub key: &'static str,
    pub scroll: &'static str,
    pub subtitle: &'static str,
    pub help: &'static str,
}

pub(crate) const SCAN: usize = 0;
pub(crate) const IDENTIFY: usize = 1;
pub(crate) const CROP: usize = 2;
pub(crate) const CLEAN: usize = 3;
pub(crate) const LIGHT: usize = 4;
pub(crate) const LAYOUT: usize = 5;

pub(crate) const ALL: [Workspace; 6] = [
    Workspace {
        name: "Scan",
        key: "ws-scan",
        scroll: "scan-scroll",
        subtitle: "",
        help: "Scanner, source and quality. Ctrl+Enter scans from any workspace",
    },
    Workspace {
        name: "Identify",
        key: "ws-identify",
        scroll: "identify-scroll",
        subtitle: "",
        help: "Choose what is on the scanned page or separate several items",
    },
    Workspace {
        name: "Crop and rotate",
        key: "ws-crop",
        scroll: "crop-scroll",
        subtitle: "Adjust the selected page",
        help: "Turning, straightening and cropping to item edges",
    },
    Workspace {
        name: "Clean up",
        key: "ws-clean",
        scroll: "clean-scroll",
        subtitle: "Changes apply to this page only",
        help: "Whiter paper, specks, stains, grain and sharpening",
    },
    Workspace {
        name: "Light and color",
        key: "ws-light",
        scroll: "recipe-scroll",
        subtitle: "",
        help: "Levels, color, tone and curve of the shown page",
    },
    Workspace {
        name: "Page layout",
        key: "ws-layout",
        scroll: "layout-scroll",
        subtitle: "Output sheet for the selected page",
        help: "Sheet size, orientation, embed vs blend and alignment",
    },
];

/// The workspace for a `panel_tab` value; anything past the end is the last one.
pub(crate) fn get(tab: usize) -> &'static Workspace {
    &ALL[index(tab)]
}

/// `panel_tab` clamped to a real workspace.
pub(crate) fn index(tab: usize) -> usize {
    tab.min(ALL.len() - 1)
}

/// Workspaces in keyboard and visual order.
pub(crate) fn tabs() -> impl Iterator<Item = (usize, &'static Workspace)> {
    ALL.iter().enumerate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_matches_the_bar() {
        let names: Vec<_> = ALL.iter().map(|w| w.name).collect();
        assert_eq!(names, ["Scan", "Identify", "Crop and rotate", "Clean up", "Light and color", "Page layout"]);
    }

    #[test]
    fn tab_maps_to_its_panel() {
        for (i, w) in ALL.iter().enumerate() {
            assert_eq!(get(i), w);
            assert_eq!(index(i), i);
        }
        assert_eq!(get(9).name, "Page layout");
        assert_eq!(index(usize::MAX), LAYOUT);
    }

    #[test]
    fn tabs_in_display_order() {
        let v: Vec<_> = tabs().map(|(i, w)| (i, w.name)).collect();
        assert_eq!(
            v,
            [
                (0, "Scan"),
                (1, "Identify"),
                (2, "Crop and rotate"),
                (3, "Clean up"),
                (4, "Light and color"),
                (5, "Page layout"),
            ]
        );
    }

    #[test]
    fn keys_are_unique_and_stable() {
        let mut keys: Vec<_> = ALL.iter().flat_map(|w| [w.key, w.scroll]).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "every tab and panel key is distinct");
        assert_eq!(ALL.map(|w| w.key), ["ws-scan", "ws-identify", "ws-crop", "ws-clean", "ws-light", "ws-layout"]);
    }

    #[test]
    fn adjust_panels_that_edit_pages_say_so() {
        assert!(!ALL[CROP].subtitle.is_empty() && !ALL[CLEAN].subtitle.is_empty() && !ALL[LAYOUT].subtitle.is_empty());
    }

    #[test]
    fn us_spelling_and_sentence_case() {
        for w in ALL {
            assert!(!w.name.contains("colour") && !w.subtitle.contains("colour") && !w.help.contains("colour"), "{w:?}");
            let rest: String = w.name.chars().skip(1).collect();
            assert_eq!(rest, rest.to_lowercase(), "sentence case: {}", w.name);
            assert!(!w.subtitle.ends_with('.'), "{w:?}");
        }
    }
}
