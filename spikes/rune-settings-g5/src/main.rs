//! G5 spike: spike 2's 200 scan options (`scan_core::ui::option_specs`) shown by the
//! schema-driven settings panel in `settings.rs`, with no per-widget state in the app.

// The generator's whole API, some of it unused by this demo (typed `get`, other rules).
#[allow(dead_code)]
mod settings;

use rune::{App, AppSpec, Cx, El, col, row, text};
use rune_kit::{Button, Kit, root};
use scan_core::ui::{self, Kind as SpecKind};
use settings::{Kind, Lens, OrdF32, Rule, Schema, Setting, SettingsPanel, Value};

thread_local! {
    static KIT: Kit = Kit::neutral(true);
}

/// The app's state: the whole options UI is one field.
struct State {
    panel: SettingsPanel,
    sets: u32,
}

const LENS: Lens<State> = Lens { get: |s| &s.panel, get_mut: |s| &mut s.panel };

/// `scan_core`'s flat option list as a schema: sections from shared label prefixes
/// ("Sharpen amount" → section "Sharpen", row "Amount"), units from the label, and an
/// "… enable" option hiding the rest of its section while it is off.
fn schema() -> Schema {
    let specs = ui::option_specs();
    let words = |l: &str| l.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let count = |page: &str, pre: &str| specs.iter().filter(|s| s.group == page && (s.label == pre || s.label.starts_with(&format!("{pre} ")))).count();
    let mut out: Vec<Setting> = Vec::new();
    for s in &specs {
        let w = words(&s.label);
        let head = w[..w.len() - 1].join(" ");
        let section = if w.len() > 1 && count(s.group, &head) >= 3 {
            head
        } else if w.len() > 1 && count(s.group, &w[0]) >= 4 {
            w[0].clone()
        } else {
            "General".to_owned()
        };
        let rest = if section == "General" { s.label.clone() } else { s.label[section.len()..].trim().to_owned() };
        let mut label = rest.clone();
        if let Some(c) = label.get(..1) {
            label = c.to_uppercase() + &label[1..];
        }
        let l = s.label.to_lowercase();
        let unit = match () {
            _ if l.contains("dpi") => "dpi",
            _ if l.contains("delay") || l.contains("interval") || l.contains("time") || l.contains("warmup") => "s",
            _ if l.contains("angle") => "°",
            _ if l.contains("exposure") => "EV",
            _ if l.contains("quality") => "%",
            _ if l.contains("cache size") || l.contains("memory") => "MB",
            _ => "",
        };
        let kind = match &s.kind {
            SpecKind::Bool => Kind::Bool,
            SpecKind::Int { min, max } => Kind::Int { min: *min, max: *max },
            SpecKind::Float { min, max } => Kind::Float { min: *min, max: *max, decimals: 2 },
            SpecKind::Choice(c) => Kind::Choice(c.clone()),
            SpecKind::Text => Kind::Text { placeholder: "" },
        };
        out.push(Setting::new(s.key.clone(), label, s.group, section, kind).unit(unit));
    }
    // "General" first within each page; stable otherwise.
    let page_of = |g: &str| ui::GROUPS.iter().position(|x| *x == g).unwrap_or(0);
    out.sort_by_key(|s| (page_of(s.page), s.section != "General"));
    // An "Enable" row hides its section's other rows while off.
    let enables: Vec<(usize, &'static str, String)> = out.iter().enumerate().filter(|(_, s)| s.label == "Enable").map(|(i, s)| (i, s.page, s.section.clone())).collect();
    for (e, page, section) in enables {
        for s in out.iter_mut().filter(|s| s.page == page && s.section == section && s.label != "Enable") {
            s.visible = Rule::On(e);
        }
    }
    Schema::new(out)
}

fn init() -> State {
    let mut panel = SettingsPanel::new(schema());
    // A few filters start on, so their sections show their other rows.
    for f in ["Sharpen", "Grain reduction", "JPEG"] {
        if let Some(i) = panel.schema().settings.iter().position(|s| s.section == f && s.label == "Enable") {
            let id = panel.schema().settings[i].id.clone();
            panel.set(&id, Value::Bool(true));
        }
    }
    panel.take_changes();
    State { panel, sets: 0 }
}

fn describe(p: &SettingsPanel, i: usize) -> String {
    let st = &p.schema().settings[i];
    let v = match p.value(&st.id) {
        Some(Value::Bool(b)) => (if *b { "on" } else { "off" }).to_owned(),
        Some(Value::Int(x)) => format!("{x} {}", st.unit),
        Some(Value::Float(x)) => format!("{:.2} {}", x.0, st.unit),
        Some(Value::Choice(c)) => match &st.kind {
            Kind::Choice(n) => n[*c].to_owned(),
            _ => String::new(),
        },
        Some(Value::Text(t)) => format!("“{t}”"),
        None => String::new(),
    };
    format!("{} › {} › {} = {}", st.page, st.section, st.label, v.trim())
}

/// Sets a spread of options from code, the way a preset or a scanner's reply would.
fn set_from_code(s: &mut State) {
    s.sets += 1;
    let n = s.panel.schema().settings.len();
    for j in 0..10 {
        let i = (s.sets as usize * 37 + j * 23) % n;
        let st = s.panel.schema().settings[i].clone();
        let v = match &st.kind {
            Kind::Bool => Value::Bool(s.sets % 2 == 1),
            Kind::Int { min, max } => Value::Int(min + (s.sets as i64 * 13 + j as i64) % (max - min + 1)),
            Kind::Float { min, max, .. } => Value::Float(OrdF32(min + (max - min) * ((s.sets as f32 * 0.29 + j as f32 * 0.11) % 1.0))),
            Kind::Choice(c) => Value::Choice((s.sets as usize + j) % c.len()),
            Kind::Text { .. } => Value::Text(format!("preset {}", s.sets)),
        };
        s.panel.set(&st.id, v);
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = KIT.with(|k| k.clone());
    let mut layer = Vec::new();
    let p = &s.panel;
    let info = |t: String| text(t).font(k.caption()).color(k.c.text_muted);
    let (texts, nums) = p.cached_states();
    let side = col()
        .w_full()
        .grow(1.0)
        .padding(16.0)
        .gap(10.0)
        .child(text("G5: schema-driven settings").font(k.ty.text_small_medium).color(k.c.text_base))
        .child(info(format!("{} options from one schema · {} modified", p.schema().settings.len(), p.modified_count())))
        .child(info(format!("Widget state held: {texts} text, {nums} number drafts")))
        .child(info(match p.last_change() {
            Some(i) => format!("Last change: {}", describe(p, i)),
            None => "Last change: none".to_owned(),
        }))
        .child(
            row()
                .gap(8.0)
                .child(Button::new("Set 10 from code").on_press(|s: &mut State| set_from_code(s)).build(&k).key("set-from-code"))
                .child(Button::new("Reset all").on_press(|s: &mut State| s.panel.reset_all()).build(&k)),
        );
    let panel = col().w(460.0).h_full().min_h(0.0).padding(12.0).fill(k.c.bg_base).child(settings::panel(p, LENS, &k, &mut layer));
    root(row().w_full().h_full().fill(k.c.page).child(panel).child(side), layer)
}

fn main() {
    App::new(AppSpec::new("SCAN-LAB G5 — settings panel", (1000.0, 800.0), init, view)).run();
}
