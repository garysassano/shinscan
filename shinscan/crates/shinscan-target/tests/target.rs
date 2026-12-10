use shinscan_target::{Placement, analyse, layout, pdf, render};

#[test]
fn pdf_is_well_formed() {
    let b = pdf(&layout());
    let s = String::from_utf8_lossy(&b);
    assert!(s.starts_with("%PDF-1.4") && s.trim_end().ends_with("%%EOF"));
    // Every xref offset points at its object.
    let xref = s.rfind("xref\n").unwrap();
    for (k, line) in s[xref..].lines().skip(3).take(5).enumerate() {
        let off: usize = line[..10].parse().unwrap();
        assert!(s[off..].starts_with(&format!("{} 0 obj", k + 1)), "object {}", k + 1);
    }
}

fn check(p: Placement, orientation: u32) {
    let l = layout();
    let r = analyse(&render(&l, p, (1360, 1880)), p.dpi, &l).unwrap();
    println!("{r}");
    let (ex, ey) = if orientation % 180 == 0 { (p.dpi * p.scale.0, p.dpi * p.scale.1) } else { (p.dpi * p.scale.1, p.dpi * p.scale.0) };
    assert_eq!(r.orientation, orientation);
    assert!((r.dpi.0 - ex).abs() < 0.1 && (r.dpi.1 - ey).abs() < 0.1, "dpi {:?}, expected {ex} {ey}", r.dpi);
    assert!((r.skew_deg - (p.degrees - orientation as f32)).abs() < 0.03, "skew {}", r.skew_deg);
    assert!(r.fit_px < 0.5 && r.shear_deg.abs() < 0.05);
    for (n, m) in &r.gray {
        assert!((n - m).abs() < 1.5, "grey {n} measured {m}");
    }
    assert!(r.colors.iter().all(|c| c.2 < 1.5));
    assert!(r.bars[0].1 > 0.9 && r.bars[0].2 > 0.9, "1 lp/mm should be fully resolved at 150 dpi");
    assert!(r.fields[0].2 < 0.5 && r.fields[2].1[0] < 1.0);
}

#[test]
fn measures_a_slightly_skewed_scan() {
    check(Placement { dpi: 150.0, scale: (1.004, 0.997), degrees: 0.7, offset: (40.0, 25.0), lid: 0.85 }, 0);
}

#[test]
fn measures_a_page_placed_upside_down() {
    check(Placement { dpi: 150.0, scale: (1.0, 1.0), degrees: 179.6, offset: (1300.0, 1850.0), lid: 0.85 }, 180);
}

fn straightened(p: Placement, size: (u32, u32)) -> (shinscan_image::PageFit, shinscan_target::Report) {
    let l = layout();
    let img = render(&l, p, size);
    let fit = shinscan_image::find_page(&img);
    let out = shinscan_image::straighten(&img, &fit);
    let r = analyse(&out, p.dpi, &l).unwrap();
    println!("{fit:?}\n{r}");
    (fit, r)
}

#[test]
fn straightens_and_crops_a_tilted_page_on_a_grey_lid() {
    let p = Placement { dpi: 100.0, scale: (1.0, 1.0), degrees: 3.0, offset: (90.0, 40.0), lid: 0.85 };
    let (fit, r) = straightened(p, (1000, 1300));
    assert!((fit.angle_deg - 3.0).abs() < 0.05, "angle {}", fit.angle_deg);
    assert_eq!(fit.edges, [true; 4]);
    assert!(r.skew_deg.abs() < 0.05, "skew after {}", r.skew_deg);
    // The cut lands just inside the paper edge.
    let (ox, oy) = r.page_origin_mm;
    assert!((-2.5..=0.0).contains(&ox) && (-2.5..=0.0).contains(&oy), "page corner {ox} {oy}");
}

#[test]
fn white_on_white_is_straightened_but_not_cut() {
    let p = Placement { dpi: 100.0, scale: (1.0, 1.0), degrees: -1.5, offset: (40.0, 40.0), lid: 1.0 };
    let (fit, r) = straightened(p, (1000, 1300));
    assert!((fit.angle_deg + 1.5).abs() < 0.05, "angle {}", fit.angle_deg);
    assert!(r.skew_deg.abs() < 0.05);
    assert_eq!(fit.crop, [0.0, 0.0, 1000.0, 1300.0], "nothing cut");
}

#[test]
fn cleanup_removes_grey_patches_and_blackens_ink() {
    let l = layout();
    let p = Placement { dpi: 100.0, scale: (1.0, 1.0), degrees: 0.0, offset: (0.0, 0.0), lid: 1.0 };
    let mut img = render(&l, p, (827, 1169));
    // Yellowish paper, a grey patch over the colour rows and the "paper" field, darker shading
    // towards the bottom, and ink that prints as dark grey: like a real office scan.
    let px = |mm: f32| (mm / 25.4 * 100.0) as usize;
    for y in 0..1169 {
        for x in 0..827 {
            let i = (y * 827 + x) * 4;
            let patch = (px(15.0)..px(80.0)).contains(&x) && (px(50.0)..px(175.0)).contains(&y);
            let shade = 1.0 - 0.08 * y as f32 / 1169.0;
            for c in 0..3 {
                let v = img.data[i + c] as f32 / 65535.0;
                let tint = [0.97, 0.95, 0.88][c];
                let v = (0.2 + 0.8 * v) * tint * shade * if patch { 0.9 } else { 1.0 };
                img.data[i + c] = (v * 65535.0) as u16;
            }
        }
    }
    let before = analyse(&img, 100.0, &l).unwrap();
    shinscan_image::clean_document(&mut img).unwrap();
    let after = analyse(&img, 100.0, &l).unwrap();
    println!("before:\n{before}\nafter:\n{after}");
    let paper = after.fields[0].1;
    assert!(paper.iter().all(|&v| v > 250.0), "paper inside the grey patch is white: {paper:?}");
    assert!(after.fields[0].2 < 1.0, "and flat");
    assert!(after.gray[0].1 < 12.0, "ink is black: {}", after.gray[0].1);
    assert!(after.gray.windows(2).all(|g| g[1].1 >= g[0].1 - 0.5), "grey steps stay in order");
    let mean = |r: &shinscan_target::Report| r.colors.iter().map(|c| c.2).sum::<f32>() / r.colors.len() as f32;
    assert!(mean(&after) < mean(&before), "colours closer to the file: {} -> {}", mean(&before), mean(&after));
}

#[test]
fn centring_moves_content_to_the_middle() {
    let l = layout();
    // The chart drawn 30 mm right of and 20 mm below the scan's corner, on a big white bed.
    let p = Placement { dpi: 100.0, scale: (1.0, 1.0), degrees: 0.0, offset: (118.0, 79.0), lid: 1.0 };
    let mut img = render(&l, p, (1100, 1400));
    let (dx, dy) = shinscan_image::center_content(&mut img, 100.0).unwrap();
    let r = analyse(&img, 100.0, &l).unwrap();
    // Content spans the left ruler to the right circles (x 3.85..200.5 mm) and the circles (y 9.5..287.5 mm).
    let (cx, cy) = (r.page_origin_mm.0 + (3.85 + 200.5) / 2.0, r.page_origin_mm.1 + 148.5);
    println!("moved {dx},{dy}; content centre {cx:.1},{cy:.1} mm; bed centre {:.1},{:.1}", 1100.0 * 0.254 / 2.0, 1400.0 * 0.254 / 2.0);
    assert!((cx - 1100.0 * 0.254 / 2.0).abs() < 1.5 && (cy - 1400.0 * 0.254 / 2.0).abs() < 1.5);
}

#[test]
fn specks_go_but_punctuation_and_text_stay() {
    let l = layout();
    let p = Placement { dpi: 300.0, scale: (1.0, 1.0), degrees: 0.0, offset: (0.0, 0.0), lid: 1.0 };
    let mut img = render(&l, p, (2480, 3508));
    let px = |mm: f32| (mm / 25.4 * 300.0) as usize;
    let dot = |img: &mut shinscan_image::Image16, x: f32, y: f32, r: f32| {
        let (cx, cy, rp) = (px(x) as i64, px(y) as i64, (r / 25.4 * 300.0) as i64);
        for dy in -rp..=rp {
            for dx in -rp..=rp {
                if dx * dx + dy * dy <= rp * rp {
                    let i = (((cy + dy) as usize) * 2480 + (cx + dx) as usize) * 4;
                    img.data[i..i + 3].copy_from_slice(&[3000; 3]);
                }
            }
        }
    };
    // Dust in the blank paper field and the empty area under the text; a "full stop" right
    // after the grey steps' bottom edge (0.4 mm away from big ink).
    dot(&mut img, 40.0, 150.0, 0.25);
    dot(&mut img, 60.0, 160.0, 0.15);
    dot(&mut img, 150.0, 262.0, 0.3);
    dot(&mut img, 100.0, 50.55, 0.2);
    // A receipt-style dashed line on its own, far from any text: 0.7 × 0.3 mm dashes every 1.9 mm.
    let dashes: Vec<usize> = (0..20)
        .flat_map(|k| {
            let x0 = px(30.0 + k as f32 * 1.9);
            (px(268.0)..px(268.3)).flat_map(move |y| (x0..x0 + px(0.7)).map(move |x| y * 2480 + x))
        })
        .collect();
    for &i in &dashes {
        img.data[i * 4..i * 4 + 3].copy_from_slice(&[6000; 3]);
    }
    let before = img.data.clone();
    let n = shinscan_image::remove_specks(&mut img, 300.0);
    assert_eq!(n, 3, "the three isolated specks");
    let at = |d: &[u16], x: f32, y: f32| d[(px(y) * 2480 + px(x)) * 4];
    assert!(at(&img.data, 40.0, 150.0) > 60000 && at(&img.data, 150.0, 262.0) > 60000);
    assert!(at(&img.data, 100.0, 50.55) < 10000, "the full stop next to ink stays");
    assert!(dashes.iter().all(|&i| img.data[i * 4] < 10000), "every dash of the dashed line stays");
    // Nothing else changed: the chart's own marks are all bigger or next to other ink.
    let changed = img.data.iter().zip(&before).filter(|(a, b)| a != b).count();
    assert!(changed < 4 * 400, "only the specks' pixels changed ({changed})");
    let r = analyse(&img, 300.0, &l).unwrap();
    assert_eq!(r.orientation, 0);
}

#[test]
fn rust_goes_and_the_text_it_touches_stays() {
    let l = layout();
    let p = Placement { dpi: 200.0, scale: (1.0, 1.0), degrees: 0.0, offset: (0.0, 0.0), lid: 1.0 };
    let mut img = render(&l, p, (1654, 2339));
    let px = |mm: f32| (mm / 25.4 * 200.0) as usize;
    // A rust streak (staple) across the top ruler's ticks: 40 mm long, 1.5 mm high.
    let rust = [0.62f32, 0.42, 0.28].map(|v| (v * 65535.0) as u16);
    let before = img.data.clone();
    for y in px(22.0)..px(23.5) {
        for x in px(30.0)..px(70.0) {
            let i = (y * 1654 + x) * 4;
            if img.data[i] > 40000 {
                img.data[i..i + 3].copy_from_slice(&rust); // over paper only, ticks stay black
            }
        }
    }
    assert!(shinscan_image::remove_stains(&mut img, 200.0) >= 1);
    let mut rust_left = 0;
    let mut ink_lost = 0;
    for (i, (a, b)) in img.data.chunks_exact(4).zip(before.chunks_exact(4)).enumerate() {
        let (x, y) = (i % 1654, i / 1654);
        let in_streak = (px(22.0)..px(23.5)).contains(&y) && (px(30.0)..px(70.0)).contains(&x);
        if in_streak && b[0] > 40000 && a[0] < 60000 {
            rust_left += 1;
        }
        if b[0] < 10000 && a[0] > 30000 {
            ink_lost += 1;
        }
    }
    assert_eq!(rust_left, 0, "every rust pixel is paper again");
    assert_eq!(ink_lost, 0, "no black pixel anywhere was whitened");
    // The chart's saturated colour patches are untouched.
    assert!(analyse(&img, 200.0, &l).unwrap().colors.iter().all(|c| c.2 < 1.5));
}
