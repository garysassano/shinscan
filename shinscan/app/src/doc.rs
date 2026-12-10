//! The document being built (DESIGN §7b): pages, each an untouched original plus its own recipe
//! (page step, quarter turns, tone). The panels edit the shown page's recipe; Export develops
//! every page from its original.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::Tx;
use shinscan_devices::{ScanRequest, Source};
use shinscan_image::{Image16, PageOptions, Tone, View};
use shinscan_settings::Value;

use crate::{Busy, State, jobs, options, tone_for};

/// One page of the document (or the preview, which is shown like a page but never exported).
pub struct Page {
    pub(crate) id: u64,
    pub(crate) original: Arc<Image16>,
    pub(crate) req: ScanRequest,
    /// Where it came from, for the status line: a file name, or empty for a scan.
    pub(crate) name: String,
    /// Page step (crop, clean, place on paper…); `None` for film or when everything is off.
    pub(crate) opts: Option<PageOptions>,
    /// Quarter turns clockwise.
    pub(crate) turns: u8,
    pub(crate) tone: Tone,
    /// The page step's result, developed live on the GPU with `tone`.
    pub(crate) rendered: Option<Arc<Image16>>,
    /// A reduced copy of `rendered` and the thumbnail made from it with the tone it shows.
    pub(crate) small: Option<Arc<Image16>>,
    pub(crate) thumb: Option<(Tone, rune::Pixels)>,
    /// What the page step did, for the status line.
    pub(crate) note: String,
    /// Quarter turns the last render added to make the text upright (0 when none).
    pub(crate) auto_turns: u8,
    /// Which connection failed over, if any.
    pub(crate) failover: String,
    /// The saved original, when kept.
    pub(crate) original_file: Option<PathBuf>,
    /// The render this page waits for; older results are dropped.
    pub(crate) rev: u64,
}

impl Page {
    pub fn dpi(&self) -> f32 {
        self.req.resolution as f32
    }
    pub fn film(&self) -> bool {
        self.req.source == Source::Film
    }
}

/// A new page with the working recipe (the panel's page options; default tone).
pub fn new_page(s: &mut State, original: Image16, req: ScanRequest, name: String) -> Page {
    s.next_id += 1;
    Page {
        id: s.next_id,
        original: Arc::new(original),
        opts: options::page_options(&s.panel, req.source),
        tone: tone_for(Some(req.source)),
        req,
        name,
        turns: 0,
        rendered: None,
        small: None,
        thumb: None,
        note: String::new(),
        auto_turns: 0,
        failover: String::new(),
        original_file: None,
        rev: 0,
    }
}

pub fn shown(s: &State) -> Option<&Page> {
    if s.on_preview { s.preview.as_ref() } else { s.sel.and_then(|i| s.pages.get(i)) }
}

pub fn shown_mut(s: &mut State) -> Option<&mut Page> {
    if s.on_preview { s.preview.as_mut() } else { s.sel.and_then(|i| s.pages.get_mut(i)) }
}

pub fn find_mut(s: &mut State, id: u64) -> Option<&mut Page> {
    if s.preview.as_ref().is_some_and(|p| p.id == id) {
        return s.preview.as_mut();
    }
    s.pages.iter_mut().find(|p| p.id == id)
}

/// Queues a render of page `id` from its original with its recipe.
pub fn render(s: &mut State, id: u64) {
    s.render_rev += 1;
    let rev = s.render_rev;
    let Some(p) = find_mut(s, id) else { return };
    p.rev = rev;
    jobs::process(jobs::RenderJob { id, rev, original: p.original.clone(), opts: p.opts, turns: p.turns, dpi: p.dpi() });
}

/// Renders on this thread (headless demos, so a `--snap` shows the finished page).
pub fn render_now(s: &mut State, id: u64) {
    let Some(p) = find_mut(s, id) else { return };
    let (img, result) = jobs::render_page(&p.original, p.opts, p.turns, p.dpi());
    p.small = Some(Arc::new(shinscan_image::reduce(&img, jobs::THUMB_MAX)));
    p.rendered = Some(Arc::new(img));
    p.note = crate::fit_note(&result).unwrap_or_default();
    p.auto_turns = result.upright;
}

/// Shows page `i` of the document.
pub fn select(s: &mut State, i: usize) {
    if i >= s.pages.len() {
        return;
    }
    s.sel = Some(i);
    s.on_preview = false;
    load_recipe(s);
    refresh_image(s, true);
}

/// Shows the preview.
pub fn show_preview(s: &mut State) {
    if s.preview.is_none() {
        return;
    }
    s.on_preview = true;
    load_recipe(s);
    refresh_image(s, true);
}

/// The panels show the shown page's recipe.
fn load_recipe(s: &mut State) {
    let Some(p) = shown(s) else { return };
    let (tone, opts, film) = (p.tone, p.opts, p.film());
    s.tone = tone;
    s.before = false;
    if !film {
        let o = opts.unwrap_or(PageOptions { straighten: false, crop: false, stains: false, despeckle: false, clean: false, center: false, paper: None, fed: false, upright: false });
        let panel = &mut s.panel;
        for (id, v) in [(options::STRAIGHTEN, o.straighten), (options::CROP, o.crop), (options::STAINS, o.stains), (options::SPECKS, o.despeckle), (options::CLEAN, o.clean), (options::CENTER, o.center)] {
            panel.set(id, Value::Bool(v));
        }
        panel.set(options::PAPER, Value::Choice(options::paper_index(o.paper)));
    }
    // Loading a recipe is not an edit.
    s.panel.take_changes();
}

/// Puts the shown page on the canvas (its rendered copy, or the original for Before);
/// `refit` fits it to the window.
pub fn refresh_image(s: &mut State, refit: bool) {
    let count = s.pages.len();
    let index = s.sel;
    let on_preview = s.on_preview;
    let before = s.before;
    let Some(p) = shown(s) else {
        s.image = None;
        s.image_rev += 1;
        return;
    };
    let img = if before { Some(p.original.clone()) } else { p.rendered.clone() };
    let what = if on_preview { "Preview".to_owned() } else { format!("Page {} of {count}", index.map_or(0, |i| i + 1)) };
    let src = if p.name.is_empty() { String::new() } else { format!(" · {}", p.name) };
    s.status = match &img {
        Some(i) => format!("{what} · {}×{} at {} dpi ({:.1} MP){src}{}{}", i.width, i.height, p.req.resolution, i.megapixels(), p.failover, if before { " · before adjustments" } else { &p.note }),
        None => format!("{what} · preparing…"),
    };
    let same = s.image.as_ref().zip(img.as_ref()).is_some_and(|(a, b)| a.size() == b.size());
    s.live_size = None;
    s.image = img;
    s.image_rev += 1;
    if refit || !same {
        s.view = View::default();
    }
}

pub fn delete_selected(s: &mut State) {
    if s.on_preview {
        s.preview = None;
        s.on_preview = false;
    } else if let Some(i) = s.sel {
        if i < s.pages.len() {
            s.pages.remove(i);
        }
    }
    s.sel = if s.pages.is_empty() { None } else { Some(s.sel.unwrap_or(0).min(s.pages.len() - 1)) };
    match (s.sel, s.preview.is_some()) {
        (Some(i), _) => select(s, i),
        (None, true) => show_preview(s),
        (None, false) => refresh_image(s, true),
    }
}

/// Takes page `id` out of the document (its original file, if kept, stays on disk), keeping
/// the shown page shown where it can.
pub fn remove_page(s: &mut State, id: u64) {
    let Some(i) = s.pages.iter().position(|p| p.id == id) else { return };
    let shown = !s.on_preview && s.sel == Some(i);
    s.pages.remove(i);
    s.sel = match s.sel {
        _ if s.pages.is_empty() => None,
        Some(j) if j > i => Some(j - 1),
        Some(j) => Some(j.min(s.pages.len() - 1)),
        None => None,
    };
    if shown {
        match (s.sel, s.preview.is_some()) {
            (Some(j), _) => select(s, j),
            (None, true) => show_preview(s),
            (None, false) => refresh_image(s, true),
        }
    }
}

/// Moves the selected page `delta` places (−1 up, +1 down).
pub fn move_selected(s: &mut State, delta: i32) {
    let Some(i) = s.sel.filter(|_| !s.on_preview) else { return };
    let j = i as i32 + delta;
    if j < 0 || j as usize >= s.pages.len() {
        return;
    }
    s.pages.swap(i, j as usize);
    s.sel = Some(j as usize);
    refresh_image(s, false);
}

/// Turns the shown page by `quarters` × 90° (lossless; part of its recipe).
pub fn rotate(s: &mut State, quarters: i32) {
    let Some(p) = shown_mut(s) else { return };
    p.turns = ((p.turns as i32 + quarters).rem_euclid(4)) as u8;
    let id = p.id;
    render(s, id);
}

/// Builds thumbnails that are missing or show an old tone (a few per frame: each is small).
/// Returns true when one changed.
pub fn update_thumbs(s: &mut State) -> bool {
    let mut built = 0;
    for p in s.pages.iter_mut().chain(s.preview.as_mut()) {
        if built >= 3 {
            break;
        }
        let Some(small) = &p.small else { continue };
        if p.thumb.as_ref().is_some_and(|(t, _)| *t == p.tone) {
            continue;
        }
        let rgb = shinscan_image::develop_rgb16(small, &p.tone);
        let rgba: Vec<u8> = rgb.chunks_exact(3).flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255]).collect();
        p.thumb = Some((p.tone, rune::Pixels::from_rgba(small.width, small.height, rgba)));
        built += 1;
    }
    built > 0
}

/// Export: asks where, then writes every page (one PDF, or a TIFF / PNG per page).
pub fn export(s: &mut State, tx: &mut Tx) {
    if s.busy != Busy::Idle {
        return;
    }
    if s.pages.is_empty() {
        s.status = "Nothing to export yet: scan or open some pages first.".into();
        return;
    }
    if let Some(i) = s.pages.iter().position(|p| p.rendered.is_none()) {
        s.status = format!("Page {} is still being prepared; export in a moment.", i + 1);
        return;
    }
    let plan = crate::save_plan(s);
    let stem = jobs::next_stem(&plan.folder, &plan.pattern);
    let mut o = rune::FileDialogOptions { title: "Export".into(), directory: Some(plan.folder.clone()), file_name: Some(format!("{stem}.pdf")), ..Default::default() };
    for (name, ext) in jobs::EXPORTS {
        o = o.filter(name, &[ext]);
    }
    tx.save_file_with_filter(o, |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(choice)) => {
            let format = choice.filter_index.or_else(|| jobs::EXPORTS.iter().position(|(_, e)| choice.path.extension().is_some_and(|x| x.eq_ignore_ascii_case(e)))).unwrap_or(0);
            export_to(s, choice.path, format);
        }
        Ok(None) => {}
        Err(e) => s.status = format!("Couldn't open the save dialog: {e}"),
    });
}

/// Exports every page (all rendered) to `path` in `jobs::EXPORTS[format]`.
pub fn export_to(s: &mut State, path: std::path::PathBuf, format: usize) {
    let pages = s.pages.iter().map(|p| jobs::ExportPage { image: p.rendered.clone().unwrap(), tone: p.tone, dpi: p.dpi() }).collect();
    s.busy = Busy::Saving;
    s.status = format!("Exporting {} page{}…", s.pages.len(), if s.pages.len() == 1 { "" } else { "s" });
    jobs::export(pages, path, format);
}

/// Open: images become pages (files are never changed).
pub fn open_dialog(s: &mut State, tx: &mut Tx) {
    let o = rune::FileDialogOptions { title: "Open images".into(), ..Default::default() }.filter("Images", &["png", "jpg", "jpeg", "tif", "tiff", "bmp"]);
    let _ = s;
    tx.open_files(o, |s: &mut State, r, _: &mut Tx| match r {
        Ok(Some(paths)) => {
            for p in paths {
                if let Err(e) = open_file(s, &p, 300, false) {
                    s.status = e;
                }
            }
        }
        Ok(None) => {}
        Err(e) => s.status = format!("Couldn't open the file dialog: {e}"),
    });
}

/// Adds an image file (PNG, JPEG, BMP or TIFF) as a page, as if scanned at `dpi`; `now` renders
/// it on this thread (headless demos).
pub fn open_file(s: &mut State, path: &Path, dpi: u32, now: bool) -> Result<(), String> {
    let is_tiff = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    let original = if is_tiff {
        shinscan_image::load_tiff(path)?
    } else {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        shinscan_devices::decode(&bytes).map_err(|e| format!("{}: {}", path.display(), e.message))?
    };
    let req = ScanRequest { source: Source::Flatbed, resolution: dpi, color_mode: shinscan_devices::ColorMode::Color, bit_depth: 8, area_mm: None };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut page = new_page(s, original, req, name);
    page.original_file = Some(path.to_path_buf());
    let id = page.id;
    s.pages.push(page);
    if now {
        render_now(s, id);
    } else {
        render(s, id);
    }
    select(s, s.pages.len() - 1);
    Ok(())
}
