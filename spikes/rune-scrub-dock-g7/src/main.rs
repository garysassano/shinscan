//! G7 spike: rune-kit `NumberField` scrubbing and `Dock` + `TabStrip` docking for a scanner app.
//!
//! Debug builds carry rune's headless tooling: `--snap`, `--script`, `--tree`.

use std::collections::{BTreeMap, HashMap};

use rune::{App, AppSpec, Cx, El, col, el, row, text};
use rune_kit::shell::{
    TabDragState, TabItem, TabOrientation, TabReorder, TabTearMove, TabTearOut, TearOutSpec,
    hit_test_leaf, hit_test_outer_edge,
};
use rune_kit::{
    Button, Dock, DockDropTarget, DockEdge, DockLayout, DockNode, Kit, NumberField,
    NumberFieldState, ScrubPhase, TabStrip,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
enum Panel {
    Preview,
    Options,
    Queue,
    Histogram,
    Curves,
    Log,
}

impl Panel {
    const ALL: [Panel; 6] =
        [Panel::Preview, Panel::Options, Panel::Queue, Panel::Histogram, Panel::Curves, Panel::Log];
    fn id(self) -> &'static str {
        match self {
            Panel::Preview => "preview",
            Panel::Options => "options",
            Panel::Queue => "queue",
            Panel::Histogram => "histogram",
            Panel::Curves => "curves",
            Panel::Log => "log",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Panel::Preview => "Preview",
            Panel::Options => "Options",
            Panel::Queue => "Scan queue",
            Panel::Histogram => "Histogram",
            Panel::Curves => "Curves",
            Panel::Log => "Scrub log",
        }
    }
    fn from_id(id: &str) -> Option<Panel> {
        Panel::ALL.into_iter().find(|p| p.id() == id)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Group {
    tabs: Vec<Panel>,
    active: usize,
    #[serde(skip)]
    drag: TabDragState,
}

impl Group {
    fn new(tabs: Vec<Panel>) -> Self {
        Group { tabs, active: 0, drag: Default::default() }
    }
}

/// What "Save layout" stores: the dock's split tree plus each leaf's tab group.
#[derive(Serialize, Deserialize)]
struct SavedLayout {
    layout: DockLayout<u32>,
    groups: BTreeMap<u32, Group>,
    next_group: u32,
}

struct State {
    // Scrub fields.
    exposure: NumberFieldState,
    resolution: NumberFieldState,
    gamma: NumberFieldState,
    crop: [NumberFieldState; 4],
    base: [NumberFieldState; 3],
    passes: NumberFieldState,
    offset: NumberFieldState,
    scrub_log: Vec<String>,
    // Docking.
    layout: DockLayout<u32>,
    groups: BTreeMap<u32, Group>,
    next_group: u32,
    leaf_rects: HashMap<u32, [f32; 4]>,
    dock_rect: [f32; 4],
    hover: Option<DockDropTarget<u32>>,
    saved: Option<String>,
    status: String,
    spare_drag: TabDragState,
}

fn default_layout() -> (DockLayout<u32>, BTreeMap<u32, Group>) {
    use rune_kit::DockAxis::{Horizontal, Vertical};
    let leaf = |id| Box::new(DockNode::Leaf(id));
    let root = DockNode::Split {
        axis: Horizontal,
        ratio: 0.62,
        first: Box::new(DockNode::Split { axis: Vertical, ratio: 0.75, first: leaf(1), second: leaf(4) }),
        second: Box::new(DockNode::Split { axis: Vertical, ratio: 0.6, first: leaf(2), second: leaf(3) }),
    };
    let mut groups = BTreeMap::new();
    groups.insert(1, Group::new(vec![Panel::Preview]));
    groups.insert(2, Group::new(vec![Panel::Options, Panel::Queue]));
    groups.insert(3, Group::new(vec![Panel::Histogram, Panel::Curves]));
    groups.insert(4, Group::new(vec![Panel::Log]));
    (DockLayout::from_root(Some(root)), groups)
}

fn init() -> State {
    let (layout, groups) = default_layout();
    let n = |v: f64| NumberFieldState::new(Some(v));
    State {
        exposure: n(0.0),
        resolution: n(1200.0),
        gamma: n(1.8),
        crop: [n(5.0), n(5.0), n(200.0), n(280.0)],
        base: [n(0.85), n(0.52), n(0.31)],
        passes: n(1.0),
        offset: n(0.0),
        scrub_log: Vec::new(),
        layout,
        groups,
        next_group: 5,
        leaf_rects: HashMap::new(),
        dock_rect: [0.0; 4],
        hover: None,
        saved: None,
        status: "Drag a tab off its strip to dock it; double-click a tab to maximize.".into(),
        spare_drag: Default::default(),
    }
}

// ---------- docking logic (app side) ----------

fn group_of(s: &State, p: Panel) -> Option<u32> {
    s.groups.iter().find(|(_, g)| g.tabs.contains(&p)).map(|(id, _)| *id)
}

/// Resolves a window point to a drop target, the same way `Dock` does for payload drags.
fn resolve_target(s: &State, pt: [f32; 2], dragged_from: u32) -> Option<DockDropTarget<u32>> {
    let [dx, dy, dw, dh] = s.dock_rect;
    if let Some(edge) = hit_test_outer_edge(pt[0] - dx, pt[1] - dy, dw, dh, 28.0) {
        return Some(DockDropTarget::Outer(edge));
    }
    for (gid, [x, y, w, h]) in &s.leaf_rects {
        if !s.layout.contains(gid) {
            continue;
        }
        if let Some(edge) = hit_test_leaf(pt[0] - x, pt[1] - y, *w, *h, 0.25) {
            let only_tab = s.groups.get(&dragged_from).is_some_and(|g| g.tabs.len() == 1);
            // No-ops: own centre, or own edge when the tab is the group's only one.
            if *gid == dragged_from && (edge == DockEdge::Center || only_tab) {
                return None;
            }
            return Some(DockDropTarget::Leaf { pane: *gid, edge });
        }
    }
    None
}

fn take_panel(s: &mut State, p: Panel) -> Option<u32> {
    let src = group_of(s, p)?;
    let g = s.groups.get_mut(&src)?;
    g.tabs.retain(|t| *t != p);
    g.active = g.active.min(g.tabs.len().saturating_sub(1));
    Some(src)
}

fn drop_empty_groups(s: &mut State) {
    let empty: Vec<u32> = s.groups.iter().filter(|(_, g)| g.tabs.is_empty()).map(|(id, _)| *id).collect();
    for id in empty {
        s.groups.remove(&id);
        s.layout.remove(&id);
        s.leaf_rects.remove(&id);
    }
}

fn new_group(s: &mut State, p: Panel) -> u32 {
    let id = s.next_group;
    s.next_group += 1;
    s.groups.insert(id, Group::new(vec![p]));
    id
}

fn apply_drop(s: &mut State, p: Panel, target: DockDropTarget<u32>) {
    match target {
        DockDropTarget::Leaf { pane: dst, edge: DockEdge::Center } => {
            take_panel(s, p);
            if let Some(g) = s.groups.get_mut(&dst) {
                g.tabs.push(p);
                g.active = g.tabs.len() - 1;
            }
            drop_empty_groups(s);
        }
        DockDropTarget::Leaf { pane: dst, edge } => {
            take_panel(s, p);
            let g = new_group(s, p);
            s.layout.dock_at_leaf(g, &dst, edge, 0.5);
            drop_empty_groups(s);
        }
        DockDropTarget::Outer(edge) => {
            take_panel(s, p);
            drop_empty_groups(s);
            let g = new_group(s, p);
            s.layout.dock_at_root(g, edge, 0.28);
        }
        DockDropTarget::Empty => {
            take_panel(s, p);
            drop_empty_groups(s);
            let g = new_group(s, p);
            s.layout.set_root(g);
        }
    }
    s.status = format!("Moved {} ({:?}).", p.title(), s.layout.pane_count());
}

fn reopen(s: &mut State, p: Panel) {
    if let Some(gid) = s.layout.panes().first().map(|g| **g) {
        let g = s.groups.get_mut(&gid).unwrap();
        g.tabs.push(p);
        g.active = g.tabs.len() - 1;
    } else {
        let g = new_group(s, p);
        s.layout.set_root(g);
    }
    s.status = format!("Reopened {}.", p.title());
}

fn save_layout(s: &mut State) {
    let saved = SavedLayout { layout: s.layout.clone(), groups: s.groups.clone(), next_group: s.next_group };
    let json = serde_json::to_string_pretty(&saved).unwrap();
    s.status = format!("Saved layout ({} bytes of JSON).", json.len());
    s.saved = Some(json);
}

fn restore_layout(s: &mut State) {
    let Some(json) = &s.saved else {
        s.status = "Nothing saved yet.".into();
        return;
    };
    let mut saved: SavedLayout = serde_json::from_str(json).unwrap();
    saved.layout.sanitize();
    s.layout = saved.layout;
    s.groups = saved.groups;
    s.next_group = saved.next_group;
    s.leaf_rects.clear();
    s.status = "Restored saved layout.".into();
}

// ---------- views ----------

fn field_row(k: &Kit, label: &str, control: El) -> El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(text(label.to_owned()).font(k.ty.ui_compact).color(k.c.text_muted).w(120.0))
        .child(control)
}

fn options_panel(s: &State, k: &Kit) -> El {
    let exposure = NumberField::new(&s.exposure)
        .label("Exposure")
        .range(-3.0..=3.0)
        .step(0.01)
        .decimals(2)
        .suffix("EV")
        .scrub_whole_field(true)
        .on_edit(|s: &mut State| &mut s.exposure)
        .on_scrub(|s: &mut State, v, phase, _| {
            let tag = match phase {
                ScrubPhase::Began => "began",
                ScrubPhase::Changed => "changed",
                ScrubPhase::Ended => "ended",
                ScrubPhase::Cancelled => "cancelled",
            };
            s.exposure.set_value(Some(v));
            if s.scrub_log.last().is_none_or(|l| !l.starts_with(tag) || tag != "changed") {
                s.scrub_log.push(format!("{tag} {v:+.2} EV"));
            } else if let Some(last) = s.scrub_log.last_mut() {
                *last = format!("{tag} {v:+.2} EV");
            }
        })
        .build(k)
        .key("exposure");
    let resolution = NumberField::new(&s.resolution)
        .label("Resolution")
        .range(50.0..=12800.0)
        .step(10.0)
        .page_step(100.0)
        .integer()
        .allow_empty(false)
        .suffix("dpi")
        .stepper(true)
        .scrub(true)
        .on_edit(|s: &mut State| &mut s.resolution)
        .build(k)
        .key("resolution");
    let gamma = NumberField::new(&s.gamma)
        .label("Gamma")
        .range(0.2..=5.0)
        .step(0.01)
        .decimals(2)
        .fixed_decimals(true)
        .scrub_whole_field(true)
        .on_edit(|s: &mut State| &mut s.gamma)
        .build(k)
        .key("gamma");
    let crop_names = ["X", "Y", "W", "H"];
    let mut crop_row = row().gap(6.0);
    for (i, name) in crop_names.iter().enumerate() {
        crop_row = crop_row.child(
            NumberField::new(&s.crop[i])
                .label(format!("Crop {name}"))
                .prefix(*name)
                .suffix("mm")
                .range(0.0..=216.0)
                .step(0.1)
                .decimals(1)
                .scrub(true)
                .width(Some(104.0))
                .on_edit(move |s: &mut State| &mut s.crop[i])
                .build(k)
                .key(format!("crop-{i}")),
        );
    }
    let mut base_row = row().gap(6.0);
    for (i, name) in ["R", "G", "B"].iter().enumerate() {
        base_row = base_row.child(
            NumberField::new(&s.base[i])
                .label(format!("Film base {name}"))
                .prefix(*name)
                .range(0.0..=1.0)
                .step(0.001)
                .decimals(3)
                .fixed_decimals(true)
                .scrub_whole_field(true)
                .width(Some(100.0))
                .on_edit(move |s: &mut State| &mut s.base[i])
                .build(k)
                .key(format!("base-{i}")),
        );
    }
    let passes = NumberField::new(&s.passes)
        .label("Passes")
        .range(1.0..=16.0)
        .integer()
        .allow_empty(false)
        .stepper(true)
        .on_edit(|s: &mut State| &mut s.passes)
        .build(k)
        .key("passes");
    let offset = NumberField::new(&s.offset)
        .label("Offset")
        .step(0.5)
        .decimals(1)
        .suffix("px")
        .scrub_whole_field(true)
        .on_edit(|s: &mut State| &mut s.offset)
        .build(k)
        .key("offset");
    let v = |n: &NumberFieldState| n.value().map_or("–".to_owned(), |v| format!("{v}"));
    col()
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .child(field_row(k, "Exposure (whole-field scrub)", exposure))
        .child(field_row(k, "Resolution (stepper + scrub)", resolution))
        .child(field_row(k, "Gamma (fixed 2 dp)", gamma))
        .child(field_row(k, "Crop (prefix handles)", crop_row))
        .child(field_row(k, "Film base RGB", base_row))
        .child(field_row(k, "Passes (no scrub)", passes))
        .child(field_row(k, "Offset (unbounded)", offset))
        .child(
            text(format!(
                "exposure={} dpi={} gamma={} crop=[{} {} {} {}] base=[{} {} {}] passes={} offset={}",
                v(&s.exposure), v(&s.resolution), v(&s.gamma),
                v(&s.crop[0]), v(&s.crop[1]), v(&s.crop[2]), v(&s.crop[3]),
                v(&s.base[0]), v(&s.base[1]), v(&s.base[2]), v(&s.passes), v(&s.offset),
            ))
            .key("values")
            .font(k.ty.mono)
            .color(k.c.text_muted),
        )
        .scroll(rune::ScrollSpec { stick_bottom: false })
}

fn placeholder(k: &Kit, label: &str, body: El) -> El {
    col()
        .w_full()
        .h_full()
        .padding(12.0)
        .gap(8.0)
        .child(text(label.to_owned()).font(k.ty.small).color(k.c.text_faint))
        .child(body)
}

fn panel_body(s: &State, p: Panel, k: &Kit) -> El {
    match p {
        Panel::Options => options_panel(s, k),
        Panel::Preview => placeholder(
            k,
            "Image viewer (GPU) goes here",
            el().w_full().grow(1.0).radius(6.0).fill(k.c.bg_deep),
        ),
        Panel::Histogram => {
            let mut bars = row().w_full().h(120.0).gap(2.0);
            for i in 0..48 {
                let x = i as f32 / 47.0;
                let h = 10.0 + 100.0 * (-(x - 0.45).powi(2) * 14.0).exp() + 18.0 * (x * 31.0).sin().abs();
                bars = bars.child(el().grow(1.0).h(h).fill(k.c.bg_accent.alpha(0.7)));
            }
            placeholder(k, "Histogram (G6)", bars)
        }
        Panel::Curves => placeholder(k, "Curve editor (G6)", el().w_full().h(140.0).radius(6.0).fill(k.c.bg_deep)),
        Panel::Queue => {
            let mut list = col().gap(4.0);
            for (i, st) in ["done", "scanning 42%", "queued", "queued"].iter().enumerate() {
                list = list.child(
                    text(format!("Frame {:02}  ·  {} dpi  ·  {st}", i + 1, s.resolution.value().unwrap_or(0.0)))
                        .font(k.ty.ui_compact)
                        .color(k.c.text_base),
                );
            }
            placeholder(k, "Scan queue", list)
        }
        Panel::Log => {
            let mut list = col().gap(2.0);
            for line in s.scrub_log.iter().rev().take(12) {
                list = list.child(text(line.clone()).font(k.ty.mono).color(k.c.text_base));
            }
            placeholder(k, "Exposure on_scrub phases (newest first)", list.key("scrub-log"))
        }
    }
}

fn group_view(s: &State, gid: u32, k: &Kit) -> El {
    let Some(g) = s.groups.get(&gid) else { return el() };
    let active = g.tabs.get(g.active).copied();
    let strip = TabStrip::<State>::new(format!("strip-{gid}"), TabOrientation::Horizontal)
        .tabs(g.tabs.iter().map(|p| TabItem::new(p.id(), p.title()).closable(true)))
        .active(active.map(Panel::id))
        .drag_state(&g.drag, move |s: &mut State| {
            if s.groups.contains_key(&gid) { &mut s.groups.get_mut(&gid).unwrap().drag } else { &mut s.spare_drag }
        })
        .tab_max_width(170.0)
        .tear_out(Some(TearOutSpec { lone: true, ..TearOutSpec::default() }))
        .on_select(move |s: &mut State, id, _| {
            if let Some(g) = s.groups.get_mut(&gid)
                && let Some(i) = g.tabs.iter().position(|p| p.id() == id)
            {
                g.active = i;
            }
        })
        .on_close(move |s: &mut State, id, _| {
            if let Some(p) = Panel::from_id(id) {
                take_panel(s, p);
                drop_empty_groups(s);
                s.status = format!("Closed {}; reopen it from the toolbar.", p.title());
            }
        })
        .on_reorder(move |s: &mut State, r: TabReorder, _| {
            if let Some(g) = s.groups.get_mut(&gid) && r.from < g.tabs.len() {
                let p = g.tabs.remove(r.from);
                let to = r.to.min(g.tabs.len());
                g.tabs.insert(to, p);
                g.active = to;
            }
        })
        .on_double_click(move |s: &mut State, _, _| {
            s.layout.toggle_maximize(gid);
        })
        .on_tear_move(move |s: &mut State, m: TabTearMove, _| {
            s.hover = if m.torn { resolve_target(s, m.window_point, gid) } else { None };
        })
        .on_tear_out(move |s: &mut State, t: TabTearOut, _| {
            let target = t.window_point.and_then(|pt| resolve_target(s, pt, gid));
            s.hover = None;
            if let (Some(p), Some(target)) = (Panel::from_id(&t.id), target) {
                apply_drop(s, p, target);
            }
        })
        .build(k);
    col()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .min_w(0.0)
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(strip.grow(0.0).h(34.0).pl(4.0).pt(4.0))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .clip_rounded(0.0)
                .children(active.map(|p| panel_body(s, p, k))),
        )
        .on_layout(move |s: &mut State, r| {
            s.leaf_rects.insert(gid, r);
        })
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = &Kit::neutral(true);
    let mut toolbar = row()
        .w_full()
        .h(44.0)
        .padding(6.0)
        .gap(6.0)
        .center_y()
        .fill(k.c.bg_deep)
        .child(Button::new("Save layout").on_press(save_layout).build(k).key("save"))
        .child(Button::new("Restore layout").on_press(restore_layout).build(k).key("restore"))
        .child(
            Button::new("Reset layout")
                .on_press(|s: &mut State| {
                    let (l, g) = default_layout();
                    s.layout = l;
                    s.groups = g;
                    s.leaf_rects.clear();
                })
                .build(k)
                .key("reset"),
        );
    for p in Panel::ALL {
        if group_of(s, p).is_none() {
            toolbar = toolbar.child(
                Button::new(format!("+ {}", p.title()))
                    .on_press(move |s: &mut State| reopen(s, p))
                    .build(k)
                    .key(format!("reopen-{}", p.id())),
            );
        }
    }
    toolbar = toolbar.child(text(s.status.clone()).font(k.ty.ui_compact).color(k.c.text_muted).key("status"));
    let dock = Dock::new(&s.layout, |gid| group_view(s, *gid, k))
        .pane_key(|gid| format!("group-{gid}"))
        .hovered(s.hover.as_ref())
        .min_pane_size(140.0)
        .divider_width(1.0)
        .handle_size(8.0)
        .on_ratio_change(|s: &mut State, path, ratio| {
            s.layout.set_ratio(path.branches(), ratio);
        })
        .on_divider_double_press(|s: &mut State, path| {
            s.layout.reset_ratio(path.branches());
        })
        .empty(text("All panels closed.").color(k.c.text_muted))
        .build(k);
    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(toolbar)
        .child(
            el().w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(dock)
                .on_layout(|s: &mut State, r| s.dock_rect = r),
        )
}

fn main() {
    App::new(AppSpec {
        scenes: &[
            ("default", |_: &mut State| {}),
            ("maximized", |s: &mut State| {
                s.layout.toggle_maximize(1);
            }),
            ("rearranged", |s: &mut State| {
                apply_drop(s, Panel::Queue, DockDropTarget::Outer(DockEdge::Bottom));
                apply_drop(s, Panel::Curves, DockDropTarget::Leaf { pane: 1, edge: DockEdge::Right });
                apply_drop(s, Panel::Log, DockDropTarget::Leaf { pane: 2, edge: DockEdge::Center });
                take_panel(s, Panel::Histogram);
                drop_empty_groups(s);
            }),
            ("roundtrip", |s: &mut State| {
                apply_drop(s, Panel::Queue, DockDropTarget::Outer(DockEdge::Left));
                save_layout(s);
                let (l, g) = default_layout();
                s.layout = l;
                s.groups = g;
                restore_layout(s);
            }),
        ],
        ..AppSpec::new("G7 scrub + dock", (1400.0, 860.0), init, view)
    })
    .run();
}
