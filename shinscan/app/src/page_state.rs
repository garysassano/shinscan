//! A page owns its edits. Widgets are a draft bound to one page ID, never a
//! second collection of recipes indexed by the currently visible workspace.
use crate::{State, doc, options::*};
use shinscan_image::PageOptions;

pub(crate) fn preserve_manual(p: &doc::Page, next: &mut PageOptions) {
    let old = p.opts.unwrap_or_default();
    for key in &p.manual {
        match key.as_str() {
            UPRIGHT => next.upright = old.upright,
            CROP => next.crop = old.crop,
            STRAIGHTEN => next.straighten = old.straighten,
            CENTER => next.center = old.center,
            CLEAN => next.clean = old.clean,
            STAINS => next.stains = old.stains,
            SPECKS => next.despeckle = old.despeckle,
            STRENGTH => next.strength = old.strength,
            GRAY => next.grayscale = old.grayscale,
            GRAIN => next.filters.grain = old.filters.grain,
            SHARPEN => next.filters.sharpen = old.filters.sharpen,
            DESCREEN => next.filters.descreen = old.filters.descreen,
            _ => {}
        }
    }
}

/// Flush before switching pages, duplicating, changing type or exporting.
/// A late worker completion or a deletion must never transfer controls to a neighbour.
pub(crate) fn commit(s: &mut State) -> bool {
    let changed = s.edits.take_changes();
    let Some(page) = doc::shown(s) else {
        return false;
    };
    if s.edit_owner != Some(page.id) {
        return false;
    }
    let tone = s.tone;
    if changed.is_empty() && page.tone == tone {
        return false;
    }
    let id = page.id;
    let mut opts = page_options(&s.edits, page.req.source);
    if let Some(o) = &mut opts {
        o.profile = page.kind.profile();
    }
    let keys = changed
        .iter()
        .map(|&i| s.edits.schema().settings[i].id.clone())
        .filter(|id| !matches!(id.as_str(), PAPER | WIDTH | HEIGHT))
        .collect::<Vec<_>>();
    let page = doc::shown_mut(s).unwrap();
    page.tone = tone;
    page.manual.extend(keys);
    if !changed.is_empty() && page.opts != opts {
        page.opts = opts;
        doc::render(s, id);
    }
    if s.before {
        s.before = false;
        doc::refresh_image(s, false);
    }
    true
}

/// Opt-in JSON Lines for scripted checks. No file names or image data.
/// Each entry describes edits against the untouched capture, never the transient
/// slider model. This also exposes which render is still outstanding.
#[cfg(feature = "dev-tools")]
pub(crate) fn record(s: &State) {
    use serde_json::json;
    use std::{
        fs::File,
        io::Write,
        sync::{Mutex, OnceLock},
    };
    static LOG: OnceLock<Option<Mutex<(File, Vec<u8>)>>> = OnceLock::new();
    let Some(log) = LOG.get_or_init(|| {
        let path = std::env::var_os("SHINSCAN_STATE_LOG")?;
        let file = File::create_new(path)
            .map_err(|e| eprintln!("State log: {e}"))
            .ok()?;
        Some(Mutex::new((file, vec![])))
    }) else {
        return;
    };
    let pages: Vec<_> = s
        .pages
        .iter()
        .chain(s.preview.iter())
        .map(|p| {
            json!({
                "id": p.id, "capture": p.capture_id, "input_px": p.original.size(), "dpi": p.req.resolution,
                "output_px": p.output_pixels(),
                "source": p.req.source.label(), "revision": p.rev, "pending": p.pending,
                "edits": {
                    "type": p.kind, "manual": p.manual, "settings": p.opts, "tone": p.tone,
                    "region": p.region, "turns": p.turns, "crop": p.crop, "marks": p.marks,
                    "redactions": p.redactions
                }
            })
        })
        .collect();
    let row = json!({
        "tab": crate::workspace::get(s.panel_tab).name, "before": s.before,
        "selected": doc::shown(s).map(|p| p.id), "owner": s.edit_owner,
        "pages": pages
    });
    let mut data = serde_json::to_vec(&row).unwrap();
    data.push(b'\n');
    if let Ok(mut log) = log.lock() {
        let (file, last) = &mut *log;
        if *last != data && file.write_all(&data).is_ok() {
            *last = data;
        }
    }
}
