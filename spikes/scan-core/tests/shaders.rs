//! Every shader parses and validates with naga, so both viewers get a working module.

fn check(name: &str, src: &str) {
    let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
}

#[test]
fn shaders_validate() {
    check("view", &scan_core::view_wgsl());
    check("hist", &scan_core::hist_wgsl());
    check("hist_draw", &scan_core::hist_draw_wgsl());
}

#[test]
fn params_is_96_bytes() {
    assert_eq!(std::mem::size_of::<scan_core::Params>(), 96);
}

#[test]
fn synthetic_negative_round_trips() {
    // Inverting the synthetic negative with its base and dmax recovers the scene (± grain).
    let img = scan_core::synthetic_negative(64, 48);
    let i = (42 * 64 + 20) * 4; // a pixel inside the grey ramp
    let raw = [img.data[i] as f32 / 65535.0, img.data[i + 1] as f32 / 65535.0, img.data[i + 2] as f32 / 65535.0];
    let d: Vec<f32> = (0..3).map(|c| (scan_core::SYNTH_BASE[c] / raw[c]).log2() / scan_core::SYNTH_DMAX).collect();
    assert!((d[0] - d[1]).abs() < 0.05 && (d[1] - d[2]).abs() < 0.05, "grey stays grey: {d:?}");
}

#[test]
fn about_200_options_in_six_groups() {
    let specs = scan_core::ui::option_specs();
    assert!((190..=220).contains(&specs.len()), "{} options", specs.len());
    for g in scan_core::ui::GROUPS {
        assert!(specs.iter().any(|s| s.group == g), "group {g} empty");
    }
    let kinds = |f: fn(&scan_core::ui::Kind) -> bool| specs.iter().filter(|s| f(&s.kind)).count();
    eprintln!(
        "{} options: {} bool, {} float, {} int, {} choice, {} text",
        specs.len(),
        kinds(|k| matches!(k, scan_core::ui::Kind::Bool)),
        kinds(|k| matches!(k, scan_core::ui::Kind::Float { .. })),
        kinds(|k| matches!(k, scan_core::ui::Kind::Int { .. })),
        kinds(|k| matches!(k, scan_core::ui::Kind::Choice(_))),
        kinds(|k| matches!(k, scan_core::ui::Kind::Text)),
    );
}

#[test]
fn cpu_develop_matches_scene() {
    // The CPU path inverts the synthetic negative like the shader: a grey-ramp pixel stays grey.
    let img = scan_core::synthetic_negative(400, 280);
    let view = scan_core::View::fit((400, 280), (400.0, 280.0));
    let mut out = Vec::new();
    scan_core::ui::develop_viewport(&img, view, &scan_core::Tone::default(), 400, 280, &mut out);
    let i = (245 * 400 + 200) * 4;
    let (b, g, r) = (out[i] as i32, out[i + 1] as i32, out[i + 2] as i32);
    assert!((r - g).abs() < 12 && (g - b).abs() < 12, "grey: {r} {g} {b}");
    let bins = scan_core::ui::histogram(&img, &scan_core::Tone::default());
    assert_eq!(bins[..256].iter().sum::<u32>(), 100 * 70);
}
