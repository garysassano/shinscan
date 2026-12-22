//! The five sections of the right panel: what a page is, and what is done to it.
//! `State::panel_tab` is an index into [`ALL`].

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub name: &'static str,
    /// One word, for the icon bar and the tabs.
    pub short: &'static str,
    pub key: &'static str,
    pub scroll: &'static str,
    pub subtitle: &'static str,
}

pub(crate) const IDENTIFY: usize = 0;
pub(crate) const CROP: usize = 1;
pub(crate) const CLEAN: usize = 2;
pub(crate) const LIGHT: usize = 3;
pub(crate) const LAYOUT: usize = 4;

pub(crate) const ALL: [Workspace; 5] = [
    Workspace {
        name: "Document type",
        short: "Type",
        key: "ws-identify",
        scroll: "identify-scroll",
        subtitle: "Sets sensible defaults for the page",
    },
    Workspace {
        name: "Crop and rotate",
        short: "Crop",
        key: "ws-crop",
        scroll: "crop-scroll",
        subtitle: "Trim, turn and straighten",
    },
    Workspace {
        name: "Clean up",
        short: "Clean",
        key: "ws-clean",
        scroll: "clean-scroll",
        subtitle: "Whiter paper, darker ink",
    },
    Workspace {
        name: "Light and color",
        short: "Color",
        key: "ws-light",
        scroll: "recipe-scroll",
        subtitle: "Levels, tone and curve",
    },
    Workspace {
        name: "Page layout",
        short: "Sheet",
        key: "ws-layout",
        scroll: "layout-scroll",
        subtitle: "The sheet this page is exported on",
    },
];

/// The section for a `panel_tab` value; anything past the end is the last one.
pub(crate) fn get(tab: usize) -> &'static Workspace {
    &ALL[index(tab)]
}

/// `panel_tab` clamped to a real section.
pub(crate) fn index(tab: usize) -> usize {
    tab.min(ALL.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_the_order_shown() {
        assert_eq!(ALL.map(|w| w.short), ["Type", "Crop", "Clean", "Color", "Sheet"]);
        assert_eq!([IDENTIFY, CROP, CLEAN, LIGHT, LAYOUT], [0, 1, 2, 3, 4]);
        for (i, w) in ALL.iter().enumerate() {
            assert_eq!((get(i), index(i)), (w, i));
        }
        assert_eq!(index(usize::MAX), LAYOUT);
    }

    #[test]
    fn keys_are_unique_and_stable() {
        let mut keys: Vec<_> = ALL.iter().flat_map(|w| [w.key, w.scroll]).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "every tab and panel key is distinct");
        assert_eq!(ALL.map(|w| w.key), ["ws-identify", "ws-crop", "ws-clean", "ws-light", "ws-layout"]);
    }

    #[test]
    fn us_spelling_and_sentence_case() {
        for w in ALL {
            assert!(!w.name.contains("colour") && !w.subtitle.contains("colour"), "{w:?}");
            let rest: String = w.name.chars().skip(1).collect();
            assert_eq!(rest, rest.to_lowercase(), "sentence case: {}", w.name);
            assert!(!w.subtitle.is_empty() && !w.subtitle.ends_with('.'), "{w:?}");
        }
    }
}
