use super::*;
use shinscan_image::Image16;
use crate::capture::BackingState;
use shinscan_image::{Curve, SheetMode};

const NOW: Time = (2026, 12, 22, 12, 0, 0);

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("shinscan-earlier-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn state(root: &Path) -> State {
    let mut s = crate::initial_state();
    s.panel.set(options::ORIGINALS_FOLDER, shinscan_settings::Value::Text(root.display().to_string()));
    s
}

/// A picture with writing-like bars, different for every `seed`.
fn image(w: u32, h: u32, seed: u32) -> Image16 {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let ink = y % 40 < 12 && (x / 9 + seed) % 3 != 0 && x > w / 8 && x < w * 7 / 8 && y > h / 8 && y < h * 7 / 8;
            let v: u16 = if ink { 20 * 257 } else { 240 * 257 };
            data.extend([v, v, v.saturating_sub(257 * (seed as u16 % 5)), u16::MAX]);
        }
    }
    Image16 { width: w, height: h, data, srgb: true }
}

fn write_scan(folder: &Path, name: &str, img: &Image16) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    let path = folder.join(name);
    let rgb: Vec<u16> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    shinscan_image::save_tiff16_dpi(&path, img.width, img.height, &rgb, Some(200.0)).unwrap();
    path
}

/// Opens every file as a plain page and renders it.
fn scan(s: &mut State, path: &Path) -> u64 {
    let (img, meta) = jobs::load_image(path).unwrap();
    let (ids, changed) = add(s, img, meta, path, vec![None], false, None);
    assert!(!changed);
    doc::render_now(s, ids[0]);
    s.pages.iter_mut().find(|p| p.id == ids[0]).unwrap().pending = false;
    ids[0]
}

fn page(s: &mut State, id: u64) -> &mut doc::Page {
    s.pages.iter_mut().find(|p| p.id == id).unwrap()
}

/// Writes the edits, as when closing.
fn close_app(s: &mut State) {
    finish(s);
}

/// Opens the pages made from the scans of folder `at` on this thread, or the `chosen` of them.
fn reopen(s: &mut State, root: &Path, at: usize, chosen: Option<&[usize]>) {
    let l = list(root, NOW);
    let (raws, all) = (l[at].entries.iter().filter(|e| e.raw).count(), l[at].entries.len());
    let left = |i: &usize| !l[at].entries[*i].removed || l[at].entries[raws..].iter().all(|e| e.removed);
    let picks: Vec<usize> = chosen.map_or_else(|| (raws..all).filter(left).collect(), |c| c.iter().map(|i| raws + i).collect());
    open_entries(s, root, at, (raws < all).then_some(&picks));
}

/// Opens these entries of folder `at` on this thread, or what the main button opens.
fn open_entries(s: &mut State, root: &Path, at: usize, chosen: Option<&[usize]>) {
    save(s);
    flush();
    s.earlier.list = Some(list(root, NOW));
    s.earlier.at = at;
    let picks = chosen.map_or_else(|| super::chosen(s), <[usize]>::to_vec);
    let folder = s.earlier.list.take().unwrap().swap_remove(at);
    let mut files: Vec<PathBuf> = Vec::new();
    // As `open`, with the loader's files handed over here.
    open(s, folder, &picks, HashMap::new());
    if let Some(o) = &s.earlier.opening {
        for f in o.entries.iter().flat_map(|e| &e.files) {
            if !files.contains(f) {
                files.push(f.clone());
            }
        }
    }
    for f in files {
        let image = jobs::load_image(&f);
        loaded(s, f, image);
    }
    assert!(s.earlier.opening.is_none());
    let ready = |s: &mut State| {
        for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
            doc::render_now(s, id);
            page(s, id).pending = false;
        }
    };
    ready(s);
    while settle(s) {}
    ready(s);
}

fn looks(s: &State) -> Vec<(u32, u32, u32)> {
    s.pages
        .iter()
        .map(|p| {
            let img = p.image().unwrap();
            let rgba = doc::developed_rgba(&crate::wide(&img), &p.tone);
            let mut sum = 0u32;
            for (i, v) in rgba.iter().enumerate() {
                sum = sum.wrapping_mul(31).wrapping_add(u32::from(*v) ^ i as u32);
            }
            (img.width, img.height, sum)
        })
        .collect()
}

#[test]
fn a_scan_opens_again_exactly_as_it_was_left() {
    let dir = Dir::new("same");
    let folder = dir.0.join("2026-12-21 20.49.31");
    let file = write_scan(&folder, "scan0001-original.tif", &image(620, 860, 1));
    let untouched = std::fs::read(&file).unwrap();

    let mut s = state(&dir.0);
    let id = scan(&mut s, &file);
    let p = page(&mut s, id);
    p.kind = Kind::Invoice(2100, 2970);
    p.opts = Some(PageOptions { clean: true, paper: Some((210.0, 297.0)), sheet_mode: SheetMode::Embed, ..Default::default() });
    p.manual = [PageField::Paper, PageField::Clean].into();
    p.turns = 1;
    p.crop = Some([0.1, 0.05, 0.93, 0.97]);
    p.marks = vec![
        Mark::Stroke { points: vec![[0.2, 0.3], [0.31, 0.37]], radius: 0.013, erase: true },
        Mark::WhiteArea([[0.6, 0.6], [0.7, 0.6], [0.7, 0.7], [0.6, 0.7]]),
    ];
    p.redactions = vec![[0.3, 0.3, 0.5, 0.4]];
    p.tone.exposure = 0.137;
    p.tone.curve = Curve::new(&[[0.0, 0.0], [0.31, 0.22], [1.0, 1.0]]);
    // Two items of one scan share its file.
    let capture = page(&mut s, id).capture_id;
    let req = page(&mut s, id).req.clone();
    let mut item = doc::new_page_for_capture(&mut s, capture, req, String::new(), None);
    item.original_file = Some(file.clone());
    item.region = Some(Item { center: [300.0, 400.0], size: [250.0, 300.0], angle_deg: 3.7 });
    s.pages.push(item);
    for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
        doc::render_now(&mut s, id);
    }
    let before = looks(&s);
    let edits: Vec<_> = s.pages.iter().map(|p| snapshot(&s, p, &folder).unwrap()).collect();
    close_app(&mut s);

    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    assert_eq!(s.pages.iter().map(|p| snapshot(&s, p, &folder).unwrap()).collect::<Vec<_>>(), edits);
    assert_eq!(looks(&s), before);
    assert_eq!(s.captures.get(s.pages[0].capture_id).unwrap().size, (620, 860));
    assert_eq!(s.pages[0].capture_id, s.pages[1].capture_id, "one copy of the scan in memory");
    assert!(matches!(s.captures.get(s.pages[0].capture_id).unwrap().backing, BackingState::OpenedFile { .. }));
    close_app(&mut s);
    assert_eq!(std::fs::read(&file).unwrap(), untouched, "the original is never written");
    let names: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names.len(), 2, "one original and its edits: {names:?}");
}

#[test]
fn two_sides_on_one_sheet_come_back_together() {
    let dir = Dir::new("sides");
    let folder = dir.0.join("2026-12-20 10.00.00");
    let mut s = state(&dir.0);
    for n in 1..=2 {
        let file = write_scan(&folder, &format!("scan000{n}-original.tif"), &image(674, 425, n));
        let id = scan(&mut s, &file);
        let p = page(&mut s, id);
        p.opts = Some(PageOptions { paper: Some((210.0, 297.0)), sheet_mode: SheetMode::Embed, ..Default::default() });
        p.kind = Kind::Id;
        doc::render_now(&mut s, id);
    }
    s.pages[1].tone.black = 0.02;
    assert!(sides::join(&mut s, 0));
    s.pages[0].redactions = vec![[0.2, 0.1, 0.4, 0.2]];
    s.pages[0].tone.gamma = 1.2;
    let id = s.pages[0].id;
    doc::render_now(&mut s, id);
    let before = looks(&s);
    close_app(&mut s);

    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    assert_eq!((s.pages.len(), s.pages[0].sides.len()), (1, 2));
    assert_eq!(s.pages[0].redactions, [[0.2, 0.1, 0.4, 0.2]]);
    assert_eq!(s.pages[0].sides[1].tone.black, 0.02);
    assert_eq!(looks(&s), before);
    // One half opened as a file comes as it was scanned, and the sheet stays as it was.
    close_app(&mut s);
    let mut s = state(&dir.0);
    let file = folder.join("scan0001-original.tif");
    opened_file(&mut s, &file);
    scan(&mut s, &file);
    assert_eq!((s.pages.len(), s.pages[0].kind), (1, Kind::Raw));
    close_app(&mut s);
    let kept = read(&folder).unwrap();
    assert!(kept.iter().any(|p| p.sides.len() == 2 && p.sides[1].tone.black == 0.02 && p.redactions.len() == 1 && !p.removed));
}

#[test]
fn removed_pages_stay_closed_until_asked_for() {
    let dir = Dir::new("removed");
    let folder = dir.0.join("2026-12-19 08.00.00");
    let mut s = state(&dir.0);
    let ids: Vec<u64> = (1..=3).map(|n| write_scan(&folder, &format!("scan000{n}-original.tif"), &image(200 + n, 260, n))).map(|f| scan(&mut s, &f)).collect();
    for &id in &ids {
        page(&mut s, id).turns = 2;
    }
    page(&mut s, ids[1]).tone.exposure = 0.5;
    doc::remove_page(&mut s, ids[1]);
    close_app(&mut s);
    let raws: Vec<bool> = list(&dir.0, NOW)[0].entries.iter().filter(|e| e.raw).map(|e| e.removed).collect();
    assert_eq!(raws, [false, true, false], "a blank back stays out of what opens");

    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    assert_eq!(s.pages.iter().map(|p| p.original_size.0).collect::<Vec<_>>(), [201, 203]);
    close_app(&mut s);
    // Asked for, it comes back with its edits, and the open pages are not opened twice.
    let l = list(&dir.0, NOW);
    let made: Vec<&Entry> = l[0].entries.iter().filter(|e| !e.raw).collect();
    let removed = made.iter().position(|e| e.removed).unwrap();
    assert_eq!(made.iter().filter(|e| open_page(&s, &folder, e).is_some()).count(), 2);
    reopen(&mut s, &dir.0, 0, Some(&[0, removed]));
    assert_eq!(s.pages.iter().map(|p| (p.original_size.0, p.tone.exposure)).collect::<Vec<_>>(), [(201, 0.0), (203, 0.0), (202, 0.5)]);

    // A finished document that was cleared opens whole.
    for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
        doc::remove_page(&mut s, id);
    }
    close_app(&mut s);
    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    assert_eq!(s.pages.len(), 3);
}

#[test]
fn opening_some_pages_keeps_the_edits_of_the_others() {
    let dir = Dir::new("some");
    let folder = dir.0.join("2026-12-18 08.00.00");
    let mut s = state(&dir.0);
    let file = write_scan(&folder, "scan0001-original.tif", &image(300, 260, 1));
    let other = write_scan(&folder, "scan0002-original.tif", &image(280, 260, 2));
    let id = scan(&mut s, &file);
    page(&mut s, id).turns = 1;
    let (capture, req) = (page(&mut s, id).capture_id, page(&mut s, id).req.clone());
    let mut second = doc::new_page_for_capture(&mut s, capture, req, String::new(), None);
    second.original_file = Some(file.clone());
    second.redactions = vec![[0.0, 0.0, 0.5, 0.5]];
    s.pages.push(second);
    let third = scan(&mut s, &other);
    page(&mut s, third).turns = 2;
    close_app(&mut s);

    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, Some(&[0]));
    assert_eq!(s.pages.len(), 1);
    s.pages[0].tone.exposure = 0.25;
    close_app(&mut s);
    let kept = read(&folder).unwrap();
    assert_eq!(kept.len(), 3);
    assert_eq!((kept[0].tone.exposure, kept[1].redactions.len(), kept[2].turns), (0.25, 1, 2));
    assert!(kept.iter().all(|p| !p.removed));
}

#[test]
fn damaged_edits_are_set_aside_and_said_so() {
    let dir = Dir::new("damaged");
    let folder = dir.0.join("2026-12-17 08.00.00");
    write_scan(&folder, "scan0001-original.tif", &image(200, 260, 1));
    // Without its redactions, a page must not pass for one that had none.
    for bad in [&b"{\"version\":1,\"pages\":[{\"file\":\"scan0001-original.tif\"}]}"[..], b"{broken", b"{\"version\":99,\"pages\":[]}"] {
        std::fs::write(folder.join(FILE), bad).unwrap();
        let mut s = state(&dir.0);
        let l = list(&dir.0, NOW);
        assert!(l[0].unreadable && l[0].entries.len() == 1);
        reopen(&mut s, &dir.0, 0, None);
        assert_eq!(s.pages.len(), 1);
        assert!(s.status.contains("blacked out"), "{}", s.status);
        close_app(&mut s);
        assert_eq!(read(&folder).unwrap().len(), 1);
        let aside = std::fs::read_dir(&folder).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("edits-unreadable")).unwrap().path();
        assert_eq!(std::fs::read(&aside).unwrap(), bad);
        std::fs::remove_file(aside).unwrap();
    }
}

#[test]
fn a_changed_original_opens_without_edits_made_on_another_picture() {
    let dir = Dir::new("changed");
    let folder = dir.0.join("2026-12-16 08.00.00");
    let file = write_scan(&folder, "scan0001-original.tif", &image(200, 260, 1));
    let mut s = state(&dir.0);
    let id = scan(&mut s, &file);
    page(&mut s, id).turns = 1;
    close_app(&mut s);
    write_scan(&folder, "scan0001-original.tif", &image(150, 160, 1));
    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    assert_eq!((s.pages[0].original_size, s.pages[0].turns), ((150, 160), 0));
    assert!(!s.toasts.entries().is_empty() && s.status.contains("changed"));
}

#[test]
fn finds_every_folder_and_loose_pictures_newest_first() {
    let dir = Dir::new("find");
    for f in ["2026-12-22 09.45.49", "2026-12-21 20.49.31", "2026-12-12 Receipt test", "2026-12-11", "2025-03-04 07.05.09", "2026/12/22/s1797928643-35752"] {
        write_scan(&dir.0.join(f), "scan0001-original.tif", &image(20, 20, 1));
    }
    // Nothing to open in these.
    std::fs::create_dir_all(dir.0.join("empty")).unwrap();
    std::fs::write(dir.0.join("empty").join("scan0004-original.png"), b"").unwrap();
    std::fs::write(dir.0.join("empty").join("notes.txt"), b"x").unwrap();
    let l = list(&dir.0, NOW);
    let of = |title: &str| l.iter().find(|f| f.title == title);
    assert!(of("Today, 09:45").is_some() && of("Yesterday, 20:49").is_some() && of("11 December").is_some() && of("4 March 2025, 07:05").is_some());
    assert_eq!(of("Receipt test").unwrap().day.as_deref(), Some("12 December"));
    assert_eq!(l.len(), 6);
    let named: Vec<&str> = l.iter().filter(|f| !f.path.to_string_lossy().contains("s1797928643")).map(|f| f.title.as_str()).collect();
    assert_eq!(named, ["Today, 09:45", "Yesterday, 20:49", "Receipt test", "11 December", "4 March 2025, 07:05"]);
    write_scan(&dir.0, "from-elsewhere.tif", &image(20, 20, 1));
    assert!(list(&dir.0, NOW).iter().any(|f| f.title == "Loose files" && f.entries.len() == 1));
    assert!(list(&dir.0.join("missing"), NOW).is_empty());
}

#[test]
fn fuzzy_search_folds_case_and_accents_across_titles_files_and_kinds() {
    let dir = Dir::new("search");
    let cafe = dir.0.join("2026-12-22 10.00.00 Café Invoice");
    let tax = dir.0.join("2026-12-21 09.00.00 Steuerbescheid");
    let f1 = write_scan(&cafe, "beleg-01.tif", &image(20, 20, 1));
    let _f2 = write_scan(&tax, "straße-scan.tif", &image(20, 20, 2));
    let mut s = state(&dir.0);
    let id = scan(&mut s, &f1);
    page(&mut s, id).kind = crate::identify::Kind::Receipt;
    close_app(&mut s);

    let mut s = state(&dir.0);
    s.earlier.list = Some(list(&dir.0, NOW));
    assert_eq!(filtered_folders(&s).len(), 2);

    // Accent-insensitive match: "cafe" matches "Café Invoice".
    s.earlier.query = rune::TextEdit::new("cafe");
    let hits = filtered_folders(&s);
    assert_eq!(hits.len(), 1);
    assert!(s.earlier.list.as_ref().unwrap()[hits[0]].title.contains("Café"));

    // Case-folding ß -> ss match on filename.
    s.earlier.query = rune::TextEdit::new("strasse");
    let hits = filtered_folders(&s);
    assert_eq!(hits.len(), 1);
    assert!(s.earlier.list.as_ref().unwrap()[hits[0]].title.contains("Steuerbescheid"));

    // Recognized page type match ("receipt").
    s.earlier.query = rune::TextEdit::new("receipt");
    let hits = filtered_folders(&s);
    assert_eq!(hits.len(), 1);
    assert!(s.earlier.list.as_ref().unwrap()[hits[0]].title.contains("Café"));
}

#[test]
fn kept_names_stay_inside_the_originals() {
    let root = Path::new(r"C:\Scans\Originals");
    let folder = root.join("2026-12-21");
    let other = root.join("2026-12-20").join("a.png");
    let name = relative(&folder, &other).unwrap();
    assert_eq!(name, "../2026-12-20/a.png");
    assert_eq!(resolve(root, &folder, &name), Some(other));
    assert_eq!(resolve(root, &folder, "a.png"), Some(folder.join("a.png")));
    for bad in ["../../secret.png", r"C:\Windows\x.png", "/x.png"] {
        assert_eq!(resolve(root, &folder, bad), None, "{bad}");
    }
}

#[test]
fn pictures_show_the_edits_and_never_what_was_blacked_out() {
    let dir = Dir::new("pictures");
    let file = write_scan(&dir.0, "scan0001-original.tif", &image(600, 800, 1));
    let mut s = state(&dir.0);
    let id = scan(&mut s, &file);
    let plain = picture(&Entry { files: vec![file.clone()], saved: None, raw: true, kind: None, removed: false }, &mut None).unwrap();
    assert!(plain.0 < plain.1 && plain.1 <= 280);
    let p = page(&mut s, id);
    (p.turns, p.redactions) = (1, vec![[0.0, 0.0, 1.0, 1.0]]);
    let saved = snapshot(&s, page_ref(&s, id), &dir.0);
    let (w, h, rgba) = picture(&Entry { files: vec![file], saved, raw: false, kind: None, removed: false }, &mut None).unwrap();
    assert!(w > h, "turned");
    assert!(rgba.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]), "blacked out");
}

fn page_ref(s: &State, id: u64) -> &doc::Page {
    s.pages.iter().find(|p| p.id == id).unwrap()
}

#[test]
fn a_page_keeps_the_way_up_it_was_found_in() {
    let dir = Dir::new("way-up");
    let folder = dir.0.join("2026-12-22 10.00.00");
    let path = write_scan(&folder, "scan0001-original.tif", &image(160, 120, 1));
    let mut s = state(&dir.0);
    let id = scan(&mut s, &path);
    // It was turned by itself, and the user turned it on from there. There is no text on it, so
    // another look would find nothing.
    let p = page(&mut s, id);
    p.opts = Some(shinscan_image::PageOptions { upright: true, ..Default::default() });
    (p.auto_turns, p.turns, p.redactions) = (1, 2, vec![[0.0, 0.0, 0.5, 0.25]]);
    close_app(&mut s);

    let mut s = state(&dir.0);
    reopen(&mut s, &dir.0, 0, None);
    let p = &s.pages[0];
    assert_eq!((p.auto_turns, p.turns, p.look_up), (1, 2, false), "three quarters in all, as before");
    assert_eq!(p.output_pixels(), Some((120, 160)));
    assert_eq!(p.redactions, [[0.0, 0.0, 0.5, 0.25]], "still on the same spot");
    // Kept again without moving on.
    close_app(&mut s);
    let kept = read(&folder).unwrap();
    assert_eq!((kept[0].turns, kept[0].upright), (2, Some(1)));
}

/// Whiten paper once darkened the ink too, without a switch of its own.
#[test]
fn a_page_cleaned_before_ink_had_its_own_switch_looks_the_same() {
    for clean in [true, false] {
        let dir = Dir::new(if clean { "ink-clean" } else { "ink-plain" });
        let folder = dir.0.join("2026-12-21 20.49.31");
        let file = write_scan(&folder, "scan0001-original.tif", &image(320, 480, 6));
        let mut s = state(&dir.0);
        let id = scan(&mut s, &file);
        page(&mut s, id).opts = Some(PageOptions { clean, darken: clean, straighten: true, ..Default::default() });
        page(&mut s, id).redactions = vec![[0.3, 0.3, 0.5, 0.4]];
        doc::render_now(&mut s, id);
        close_app(&mut s);
        let edits = folder.join("edits.json");
        let now = std::fs::read_to_string(&edits).unwrap();
        let old: String = now.split_inclusive(',').filter(|part| !part.contains("\"darken\"")).collect();
        assert_ne!(old, now);
        std::fs::write(&edits, old).unwrap();
        let kept = read(&folder).unwrap()[0].opts.unwrap();
        assert_eq!((kept.clean, kept.darken), (clean, clean));
    }
}

#[test]
fn a_receipt_saved_with_one_of_the_old_types_keeps_its_edits() {
    for (kind, profile) in [("Terminal", "NarrowReceipt"), ("Store", "WideReceipt")] {
        let dir = Dir::new(kind);
        let folder = dir.0.join("2026-12-21 20.49.31");
        let file = write_scan(&folder, "scan0001-original.tif", &image(320, 480, 6));
        let mut s = state(&dir.0);
        let id = scan(&mut s, &file);
        let p = page(&mut s, id);
        p.kind = Kind::Receipt;
        p.opts = Some(PageOptions { clean: true, profile: shinscan_image::ItemProfile::Receipt, ..Default::default() });
        p.redactions = vec![[0.3, 0.3, 0.5, 0.4]];
        doc::render_now(&mut s, id);
        close_app(&mut s);

        let edits = folder.join("edits.json");
        let now = std::fs::read_to_string(&edits).unwrap();
        let old = now.replace(r#""kind": "Receipt""#, &format!(r#""kind": "{kind}""#)).replace(r#""profile": "Receipt""#, &format!(r#""profile": "{profile}""#));
        let old = old.replace(r#""kind":"Receipt""#, &format!(r#""kind":"{kind}""#)).replace(r#""profile":"Receipt""#, &format!(r#""profile":"{profile}""#));
        assert!(old.contains(kind) && old.contains(profile), "{old}");
        std::fs::write(&edits, old).unwrap();

        let mut s = state(&dir.0);
        reopen(&mut s, &dir.0, 0, None);
        let p = &s.pages[0];
        assert_eq!((p.kind, p.opts.unwrap().profile), (Kind::Receipt, shinscan_image::ItemProfile::Receipt));
        assert_eq!(p.redactions, [[0.3, 0.3, 0.5, 0.4]]);
        close_app(&mut s);
    }
}

#[test]
fn the_raw_scan_stays_and_opens_first_whatever_was_made_from_it() {
    let dir = Dir::new("raw");
    let folder = dir.0.join("2026-12-22 13.01.00");
    let file = write_scan(&folder, "scan0001-original.tif", &image(620, 860, 1));
    let parts = [[150.0, 200.0], [450.0, 600.0]].map(|center| (Item { center, size: [220.0, 300.0], angle_deg: 1.0 }, Kind::Raw));
    let split = |s: &mut State| {
        let n = s.pages.iter().position(|p| p.region.is_none()).unwrap();
        s.pages[n].offer = Some(crate::multi::Offer::new(&parts));
        doc::select(s, n);
        crate::multi::split(s);
        for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
            doc::render_now(s, id);
        }
    };
    let mut s = state(&dir.0);
    scan(&mut s, &file);
    split(&mut s);
    assert_eq!(s.pages.len(), 2);
    s.pages[0].redactions = vec![[0.1, 0.1, 0.4, 0.3]];
    close_app(&mut s);

    // The main button opens the scan, and the two pages stay as they were left.
    let kinds = |dir: &Dir| list(&dir.0, NOW)[0].entries.iter().map(|e| (e.raw, e.removed)).collect::<Vec<_>>();
    assert_eq!(kinds(&dir), [(true, false), (false, false), (false, false)]);
    let mut s = state(&dir.0);
    open_entries(&mut s, &dir.0, 0, None);
    assert!(s.pages.len() == 1 && s.pages[0].region.is_none() && s.pages[0].opts.is_none() && s.pages[0].redactions.is_empty());
    close_app(&mut s);
    assert_eq!(kinds(&dir), [(true, false), (false, false), (false, false)]);
    let kept = read(&folder).unwrap();
    assert_eq!(kept.iter().filter(|p| p.redactions.len() == 1).count(), 1);

    // Split the same way again: only what differs is kept beside what was.
    split(&mut s);
    close_app(&mut s);
    assert_eq!(kinds(&dir).len(), 4);
    // Everything closed: the scan is still there, and still what opens.
    for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
        doc::remove_page(&mut s, id);
    }
    close_app(&mut s);
    let mut s = state(&dir.0);
    open_entries(&mut s, &dir.0, 0, None);
    assert!(s.pages.len() == 1 && s.pages[0].region.is_none());
}

/// Edits win. The raw scan stays there to start over from, as the type it had.
#[test]
fn an_edited_scan_opens_as_it_was_left_and_a_raw_one_like_a_new_scan() {
    let dir = Dir::new("as-left");
    let folder = dir.0.join("2026-12-23 09.00.00");
    let edited = write_scan(&folder, "scan0001-original.tif", &image(620, 860, 1));
    let raw = write_scan(&folder, "scan0002-original.tif", &image(620, 860, 2));
    let mut s = state(&dir.0);
    let id = scan(&mut s, &edited);
    let p = page(&mut s, id);
    p.kind = Kind::Receipt;
    p.opts = Some(PageOptions { straighten: true, ..Default::default() });
    p.redactions = vec![[0.3, 0.3, 0.5, 0.4]];
    close_app(&mut s);

    // The main button.
    let mut s = state(&dir.0);
    open_entries(&mut s, &dir.0, 0, None);
    assert_eq!(s.pages.len(), 2);
    let find = |s: &State, f: &Path| s.pages.iter().position(|p| p.original_file.as_deref() == Some(f)).unwrap();
    let (a, b) = (find(&s, &edited), find(&s, &raw));
    assert!(s.pages[a].kind == Kind::Receipt && s.pages[a].redactions.len() == 1 && !s.pages[a].auto_identify);
    assert!(s.pages[b].opts.is_none() && s.pages[b].auto_identify && s.pages[b].known_kind.is_none());

    // The raw scan, picked.
    let mut s = state(&dir.0);
    open_entries(&mut s, &dir.0, 0, Some(&[0]));
    let p = &s.pages[0];
    assert!(p.opts.is_none() && p.redactions.is_empty() && p.auto_identify && p.known_kind == Some(Kind::Receipt));

    // The same files from the file dialog.
    let mut s = state(&dir.0);
    let left = opened_file(&mut s, &edited).unwrap();
    let (img, meta) = jobs::load_image(&edited).unwrap();
    as_left(&mut s, img, meta, &edited, left);
    assert!(s.pages[0].kind == Kind::Receipt && s.pages[0].redactions.len() == 1 && !s.pages[0].auto_identify);
    assert!(opened_file(&mut s, &raw).is_none());
    close_app(&mut s);
    assert_eq!(read(&folder).unwrap().iter().filter(|p| p.redactions.len() == 1).count(), 1, "kept once");
}

#[test]
fn only_scans_are_set_up_by_themselves() {
    let facts = |dpi, provenance| SourceFacts { dpi_x: dpi, dpi_y: dpi, dpi_provenance: provenance, ..Default::default() };
    use shinscan_image::DpiProvenance::{Assumed, Header};
    let is = |name: &str, size, f: &SourceFacts| doc::is_scan(Path::new(name), size, f);
    let header = facts(300.0, Header);
    // ShinScan's own, of any size, and a whole glass, Letter sheet or A3 from another program.
    assert!(is("scan0001-original.png", (900, 500), &header));
    assert!(is("doc.png", (2550, 3507), &header) && is("doc.png", (3300, 2550), &header) && is("doc.png", (3508, 4961), &header));
    // A phone photo, a cut-out card, a screen picture, and a sheet of unknown size.
    assert!(!is("photo.jpg", (3024, 4032), &header) && !is("card.png", (1011, 638), &header));
    assert!(!is("screen.png", (816, 1056), &facts(96.0, Header)) && !is("doc.png", (2550, 3507), &facts(300.0, Assumed)));
}

#[test]
fn opened_files_are_kept_with_the_pages_made_from_them() {
    let (dir, other) = (Dir::new("open"), Dir::new("open-from"));
    // From ShinScan on another computer, where a page was turned.
    let from = other.0.join("2026-11-02 10.00.00");
    let file = write_scan(&from, "scan0001-original.tif", &image(300, 200, 1));
    let mut s = state(&other.0);
    let id = scan(&mut s, &file);
    page(&mut s, id).turns = 1;
    close_app(&mut s);
    let open = |paths: &[PathBuf], now| Keeper::new(dir.0.clone(), paths, now);
    let mut k = open(&[file.clone()], NOW).unwrap();
    let kept = k.image(&file).unwrap();
    assert!(k.failed.is_none() && file.is_file(), "nothing is taken away");
    assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(&file).unwrap());
    let l = list(&dir.0, NOW);
    assert_eq!((l.len(), l[0].title.as_str(), l[0].entries.len()), (1, "scan0001-original", 2));
    assert!(l[0].day.as_deref().is_some_and(|d| d.starts_with("Today, ")), "{:?}", l[0].day);

    // Opened again, or from there: the same copy, and no other.
    assert_eq!(open(&[file.clone()], NOW).unwrap().image(&file), Some(kept.clone()));
    assert!(open(&[kept], NOW).is_none());
    // Two others of one name both stay, and what can't be copied is said.
    let twins = [write_scan(&other.0.join("b"), "page.tif", &image(100, 120, 2)), write_scan(&other.0.join("c"), "page.tif", &image(110, 140, 3))];
    let mut k = open(&twins, NOW).unwrap();
    assert_ne!(k.image(&twins[0]).unwrap(), k.image(&twins[1]).unwrap());
    let l = list(&dir.0, NOW);
    assert!(l.iter().any(|f| f.title == "page and 1 more" && f.entries.len() == 2));

    // A page of a PDF is kept once too.
    let pdf = other.0.join("letter.pdf");
    std::fs::write(&pdf, b"stands for a PDF").unwrap();
    let (img, facts) = jobs::load_image(&file).unwrap();
    let page = |k: &mut Keeper| k.pdf_page(&pdf, 0, 2, &img, &facts).unwrap();
    let first = page(&mut open(&[pdf.clone()], NOW).unwrap());
    assert!(first.ends_with("letter 001.png"));
    assert_eq!(jobs::load_image(&first).unwrap().0.size(), img.size());
    assert_eq!(page(&mut open(&[pdf.clone()], NOW).unwrap()), first);
}

/// An export must not write over the file a page was opened from, though the page now uses a copy.
#[test]
fn a_kept_copy_still_knows_the_file_it_came_from() {
    let dir = Dir::new("open-source");
    let mut s = state(&dir.0);
    let (from, kept) = (PathBuf::from("C:/elsewhere/letter.png"), dir.0.join("letter.png"));
    assert_eq!(note_kept(&mut s, from.clone(), None), from);
    assert!(s.opened_from.is_empty());
    assert_eq!(note_kept(&mut s, from.clone(), Some(kept.clone())), kept);
    assert_eq!(s.opened_from.get(&kept), Some(&from));
}

/// The list has its final cards from the first moment: nothing comes twice, goes away or moves,
/// and the first page is the one shown.
#[test]
fn the_page_list_stands_still_while_pages_open() {
    let dir = Dir::new("steady");
    let folder = dir.0.join("2026-12-22 08.00.00");
    let mut s = state(&dir.0);
    let files: Vec<PathBuf> = (1..=3).map(|n| write_scan(&folder, &format!("scan000{n}-original.tif"), &image(200 + n, 260, n))).collect();
    let ids: Vec<u64> = files.iter().map(|f| scan(&mut s, f)).collect();
    page(&mut s, ids[2]).turns = 1;
    assert!(sides::join(&mut s, 0));
    close_app(&mut s);

    let mut s = state(&dir.0);
    let f = list(&dir.0, NOW).remove(0);
    // The three raw scans, the sheet with two of them, and the turned page.
    let all: Vec<usize> = (0..f.entries.len()).collect();
    assert_eq!(all.len(), 5);
    let same = |s: &State, when: &str| {
        assert_eq!(cards(s).len(), 5, "{when}");
        for (n, card) in cards(s).iter().enumerate() {
            match card {
                Card::Slot(i) => assert_eq!(*i, n, "{when}"),
                Card::Page(i) => assert!(s.earlier.slots.get(n).is_none_or(|l| l.page == Some(s.pages[*i].id)), "{when}"),
            }
        }
        assert!(matches!(selected_card(s), Some(c) if c == cards(s)[0]), "{when}");
    };
    open(&mut s, f, &all, HashMap::new());
    same(&s, "at once");
    // The second file is the quickest.
    for file in [&files[1], &files[0], &files[2]] {
        loaded(&mut s, file.clone(), jobs::load_image(file));
        same(&s, "while they come in");
    }
    for id in s.pages.iter().map(|p| p.id).collect::<Vec<_>>() {
        doc::render_now(&mut s, id);
        page(&mut s, id).pending = false;
    }
    let first = s.selection;
    while settle(&mut s) {
        same(&s, "while they are put together");
    }
    assert_eq!((s.pages.len(), s.selection, place(&s)), (5, first, (1, 5)));
    assert!(s.pages[3].sides.len() == 2 && s.earlier.slots.is_empty());

    // Another page picked meanwhile stays the one shown.
    let picked = s.pages[2].id;
    s.earlier.show_first = Some(s.selection);
    doc::select_id(&mut s, picked);
    show_first(&mut s);
    assert_eq!(s.selection, Selection::Page(picked));
}
