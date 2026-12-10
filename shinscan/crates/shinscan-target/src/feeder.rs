//! Feeder (ADF) test set: six A4 pages, each checking one thing a multi-page scan must get
//! right. Every page carries its number in large type, an arrow to its top, corner circles
//! 10 mm in from each corner (skew and scale) and millimetre rulers down both sides (feeders
//! stretch or squash pages when the rollers slip).

use crate::{Layout, Mark, Rect, Shape, Text, Turn};

const BLACK: [f32; 3] = [0.0; 3];

fn empty() -> Layout {
    Layout { marks: Vec::new(), texts: Vec::new(), fiducials: [(0.0, 0.0); 4], fiducial_r: 0.0, gray: Vec::new(), colors: Vec::new(), bars: Vec::new(), fields: Vec::new(), ramp: Rect::new(0.0, 0.0, 0.0, 0.0) }
}

fn text(l: &mut Layout, x: f32, y: f32, pt: f32, s: &str) {
    l.texts.push(Text { x, y, pt, s: s.into() });
}

fn rect(l: &mut Layout, r: Rect, rgb: [f32; 3]) {
    l.marks.push(Mark { shape: Shape::Rect(r), rgb });
}

/// Number, arrow, corner circles and rulers on a `w` × `h` mm page.
fn frame(l: &mut Layout, (w, h): (f32, f32), n: usize, title: &str, lines: &[&str]) {
    let r = 2.5;
    l.fiducials = [(10.0, 10.0), (w - 10.0, 10.0), (w - 10.0, h - 10.0), (10.0, h - 10.0)];
    l.fiducial_r = r;
    for (cx, cy) in l.fiducials {
        l.marks.push(Mark { shape: Shape::Circle { cx, cy, r }, rgb: BLACK });
    }
    // Rulers: 1 mm ticks, longer every 5 and 10 mm, from 20 mm to h - 20 mm.
    for x0 in [6.0, w - 6.0] {
        let dir = if x0 < w / 2.0 { 1.0 } else { -1.0 };
        rect(l, Rect::new(x0.min(x0 + dir * 0.3), 20.0, 0.3, h - 40.0), BLACK);
        let mut mm = 20.0;
        while mm <= h - 20.0 + 0.01 {
            let k = mm.round() as i32;
            let len = if k % 10 == 0 { 4.0 } else if k % 5 == 0 { 2.5 } else { 1.5 };
            let x = if dir > 0.0 { x0 } else { x0 - len };
            rect(l, Rect::new(x, mm - 0.1, len, 0.2), BLACK);
            if k % 50 == 0 {
                text(l, if dir > 0.0 { x0 + 5.0 } else { x0 - 12.0 }, mm + 1.2, 6.0, &k.to_string());
            }
            mm += 1.0;
        }
    }
    // Arrow to the top, right of the number.
    let ax = w - 45.0;
    l.marks.push(Mark { shape: Shape::Poly(vec![(ax, 22.0), (ax + 10.0, 36.0), (ax + 3.5, 36.0), (ax + 3.5, 58.0), (ax - 3.5, 58.0), (ax - 3.5, 36.0), (ax - 10.0, 36.0)]), rgb: BLACK });
    text(l, ax - 5.0, 66.0, 10.0, "TOP");
    text(l, 22.0, 70.0, 140.0, &n.to_string());
    text(l, 22.0, 88.0, 16.0, title);
    for (i, s) in lines.iter().enumerate() {
        text(l, 22.0, 100.0 + i as f32 * 6.0, 11.0, s);
    }
}

const PANGRAMS: [&str; 4] = [
    "The quick brown fox jumps over the lazy dog 0123456789.",
    "Pack my box with five dozen liquor jugs: 2,480 x 3,508 px.",
    "Sphinx of black quartz, judge my vow (A4 210 x 297 mm).",
    "How vexingly quick daft zebras jump! Invoice no. 7041-B.",
];

fn body(l: &mut Layout, y0: f32, rows: usize, pt: f32, w: f32) {
    let step = pt * 0.3528 * 1.45;
    for i in 0..rows {
        let s = PANGRAMS[i % 4];
        let s = if w > 220.0 { format!("{s} {}", PANGRAMS[(i + 1) % 4]) } else { s.to_string() };
        text(l, 22.0, y0 + i as f32 * step, pt, &s);
    }
}

/// The six pages, in feeding order, with how each is printed.
pub fn feeder_pages() -> Vec<(Layout, Turn)> {
    let a4 = (210.0, 297.0);
    let mut pages = Vec::new();

    let mut p = empty();
    frame(&mut p, a4, 1, "Feeder test 1 of 6: a normal page", &[
        "Put all six pages in the feeder face up (as the feeder's icon shows), page 1 on top.",
        "Corner circles are 190 x 277 mm apart (centre to centre); rulers check the feed length.",
    ]);
    body(&mut p, 130.0, 24, 10.0, a4.0);
    pages.push((p, Turn::Upright));

    let mut p = empty();
    frame(&mut p, a4, 2, "Feeder test 2 of 6: grey and colour", &["Grey steps 0-100% and six colours: checks colour mode and levels on a fed page."]);
    for i in 0..11 {
        let v = i as f32 / 10.0;
        rect(&mut p, Rect::new(22.0 + i as f32 * 15.0, 120.0, 15.0, 25.0), [v, v, v]);
    }
    let cols = [[0.9, 0.1, 0.1], [0.95, 0.6, 0.1], [0.95, 0.9, 0.1], [0.1, 0.7, 0.2], [0.1, 0.4, 0.9], [0.6, 0.2, 0.8]];
    for (i, c) in cols.iter().enumerate() {
        rect(&mut p, Rect::new(22.0 + i as f32 * 27.5, 155.0, 25.0, 25.0), *c);
    }
    body(&mut p, 195.0, 12, 10.0, a4.0);
    pages.push((p, Turn::Upright));

    // Nearly blank, like the back of a one-sided sheet: only a small note at the bottom.
    let mut p = empty();
    text(&mut p, 80.0, 290.0, 6.0, "Feeder test 3 of 6: almost blank (blank-page test)");
    pages.push((p, Turn::Upright));

    let mut p = empty();
    frame(&mut p, a4, 4, "Feeder test 4 of 6: printed upside down", &["Comes out of the scanner upside down; ShinScan should turn it upright."]);
    body(&mut p, 120.0, 26, 10.0, a4.0);
    pages.push((p, Turn::Half));

    let land = (297.0, 210.0);
    let mut p = empty();
    frame(&mut p, land, 5, "Feeder test 5 of 6: a landscape page", &["Printed sideways; ShinScan should turn it so this text reads normally."]);
    body(&mut p, 120.0, 12, 10.0, land.0);
    pages.push((p, Turn::Quarter));

    let mut p = empty();
    frame(&mut p, a4, 6, "Feeder test 6 of 6: small dense text (last page)", &["8, 7 and 6 pt text: checks sharpness and that the last page is not dropped."]);
    for (i, pt) in [8.0, 7.0, 6.0].iter().enumerate() {
        body(&mut p, 118.0 + i as f32 * 58.0, [13, 14, 16][i], *pt, a4.0);
    }
    pages.push((p, Turn::Upright));
    pages
}
