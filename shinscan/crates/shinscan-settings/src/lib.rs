//! ShinScan settings panel: schema-driven option UI on rune (design: docs/rune-gaps/G5-settings-panel.md).
//!
//! One [`Setting`] per option generates its control. [`SettingsPanel`] owns the values and every
//! widget's state (text drafts, number drafts, the open dropdown, folded sections, the search
//! query); the app keeps one panel and hands [`panel`] a [`Lens`] to it. Built on G1's rules:
//! options are paged into tabs, every row is a `memo` keyed by the option id and versioned by a
//! per-option revision, a select builds its trigger in the row and its overlay at the root, and
//! only the search-all list uses `virtual_rows`, with a small overscan.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, GrowthSpec, ScrollSpec, TextEdit, col, el, memo, row, text};
use rune_kit::{Badge, Button, ButtonVariant, Checkbox, Collapsible, ControlSize, IconButton, IconButtonVariant, Kit, NumberField, NumberFieldState, Select, Slider, TextInput};

// ---------------------------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64 },
    Float { min: f32, max: f32, decimals: usize },
    /// Option labels; the value is an index. Devices can replace them at run time
    /// ([`SettingsPanel::set_choices`]).
    Choice(Vec<String>),
    Text { placeholder: &'static str },
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(OrdF32),
    Choice(usize),
    Text(String),
}

/// An `f32` that hashes by its bits, so values can version memos and presets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrdF32(pub f32);
impl std::hash::Hash for OrdF32 {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.to_bits().hash(h)
    }
}

/// When a setting is shown, from other settings' values (declarative, so it can be listed,
/// saved and checked; `Custom` is the escape hatch).
#[derive(Clone, Debug)]
pub enum Rule {
    Always,
    /// Shown while the bool setting at this index is on.
    On(usize),
    /// Shown while the setting at this index has this value.
    Equals(usize, Value),
    Custom(fn(&[Value]) -> bool),
}

impl Rule {
    fn holds(&self, v: &[Value]) -> bool {
        match self {
            Rule::Always => true,
            Rule::On(i) => v[*i] == Value::Bool(true),
            Rule::Equals(i, x) => v[*i] == *x,
            Rule::Custom(f) => f(v),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Setting {
    /// Stable key: values are saved and found under it.
    pub id: String,
    /// What the row says, within its section ("Amount" under "Sharpen").
    pub label: String,
    pub page: &'static str,
    pub section: String,
    pub kind: Kind,
    pub default: Value,
    pub unit: &'static str,
    pub visible: Rule,
}

impl Setting {
    pub fn new(id: impl Into<String>, label: impl Into<String>, page: &'static str, section: impl Into<String>, kind: Kind) -> Setting {
        let default = match &kind {
            Kind::Bool => Value::Bool(false),
            Kind::Int { min, max } => Value::Int((min + max) / 2),
            Kind::Float { min, max, .. } => Value::Float(OrdF32((min + max) / 2.0)),
            Kind::Choice(_) => Value::Choice(0),
            Kind::Text { .. } => Value::Text(String::new()),
        };
        Setting { id: id.into(), label: label.into(), page, section: section.into(), kind, default, unit: "", visible: Rule::Always }
    }
    pub fn unit(mut self, u: &'static str) -> Self {
        self.unit = u;
        self
    }
    pub fn visible(mut self, r: Rule) -> Self {
        self.visible = r;
        self
    }
    pub fn default(mut self, v: Value) -> Self {
        self.default = v;
        self
    }
}

#[derive(Clone)]
pub struct Section {
    pub page: usize,
    pub name: String,
    pub items: Vec<usize>,
}

#[derive(Clone)]
pub struct Schema {
    pub settings: Vec<Setting>,
    pub pages: Vec<&'static str>,
    pub sections: Vec<Section>,
    index: HashMap<String, usize>,
}

impl Schema {
    /// Pages and sections in order of first appearance.
    pub fn new(settings: Vec<Setting>) -> Schema {
        let (mut pages, mut sections) = (Vec::<&'static str>::new(), Vec::<Section>::new());
        for (i, s) in settings.iter().enumerate() {
            let page = pages.iter().position(|p| *p == s.page).unwrap_or_else(|| {
                pages.push(s.page);
                pages.len() - 1
            });
            match sections.iter_mut().find(|x| x.page == page && x.name == s.section) {
                Some(x) => x.items.push(i),
                None => sections.push(Section { page, name: s.section.clone(), items: vec![i] }),
            }
        }
        let index = settings.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        Schema { settings, pages, sections, index }
    }
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

/// Typed reads: `panel.get::<f32>("opt12")`.
pub trait FromValue: Sized {
    fn from_value(v: &Value) -> Option<Self>;
}
impl FromValue for bool {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Bool(b) = v { Some(*b) } else { None }
    }
}
impl FromValue for i64 {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Int(x) = v { Some(*x) } else { None }
    }
}
impl FromValue for f32 {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Float(x) = v { Some(x.0) } else { None }
    }
}
impl Value {
    fn from_value_index(v: &Value) -> Option<usize> {
        if let Value::Choice(x) = v { Some(*x) } else { None }
    }
}

impl FromValue for usize {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Choice(x) = v { Some(*x) } else { None }
    }
}
impl FromValue for String {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Text(t) = v { Some(t.clone()) } else { None }
    }
}

/// The panel's whole state: values plus all widget state. Widget state is a cache, made on a
/// field's first edit and dropped when code sets the value, so it grows with fields touched.
pub struct SettingsPanel {
    schema: Rc<Schema>,
    values: Vec<Value>,
    /// Per-option revision: every row's memo version. Bumped by handlers and by `set`.
    rev: Vec<u64>,
    edits: HashMap<usize, TextEdit>,
    nums: HashMap<usize, NumberFieldState>,
    open_select: Option<usize>,
    page: usize,
    folded: Vec<bool>,
    query: TextEdit,
    changes: Vec<usize>,
}

impl SettingsPanel {
    pub fn new(schema: Schema) -> SettingsPanel {
        let values: Vec<Value> = schema.settings.iter().map(|s| s.default.clone()).collect();
        SettingsPanel {
            rev: vec![0; values.len()],
            values,
            edits: HashMap::new(),
            nums: HashMap::new(),
            open_select: None,
            page: 0,
            folded: vec![false; schema.sections.len()],
            query: TextEdit::new(""),
            changes: Vec::new(),
            schema: Rc::new(schema),
        }
    }
    pub fn schema(&self) -> &Schema {
        &self.schema
    }
    pub fn value(&self, id: &str) -> Option<&Value> {
        self.schema.index_of(id).map(|i| &self.values[i])
    }
    pub fn get<T: FromValue>(&self, id: &str) -> Option<T> {
        self.value(id).and_then(T::from_value)
    }
    /// Sets a value from code: the field shows it at once (its draft, if any, is dropped).
    pub fn set(&mut self, id: &str, v: Value) {
        if let Some(i) = self.schema.index_of(id) {
            self.edits.remove(&i);
            self.nums.remove(&i);
            self.write(i, v);
        }
    }
    /// Replaces a choice option's labels (e.g. the resolutions a newly opened scanner offers) and
    /// selects `select`, or keeps the current label if it still exists. Records a change.
    pub fn set_choices(&mut self, id: &str, choices: Vec<String>, select: Option<usize>) {
        let Some(i) = self.schema.index_of(id) else { return };
        let Kind::Choice(old) = &self.schema.settings[i].kind else { return };
        let keep = Value::from_value_index(&self.values[i]).and_then(|c| old.get(c)).and_then(|l| choices.iter().position(|n| n == l));
        let pick = select.or(keep).unwrap_or(0).min(choices.len().saturating_sub(1));
        let schema = Rc::make_mut(&mut self.schema);
        schema.settings[i].kind = Kind::Choice(choices);
        schema.settings[i].default = Value::Choice(pick);
        if self.open_select == Some(i) {
            self.open_select = None;
        }
        self.write(i, Value::Choice(pick));
    }
    /// Whether one of the pickers has its list open.
    pub fn picking(&self) -> bool {
        self.open_select.is_some()
    }
    /// The names a choice option offers now.
    pub fn choices(&self, id: &str) -> &[String] {
        match self.schema.index_of(id).map(|i| &self.schema.settings[i].kind) {
            Some(Kind::Choice(n)) => n,
            _ => &[],
        }
    }
    /// The label of a choice option's current value.
    pub fn choice_label(&self, id: &str) -> Option<&str> {
        let i = self.schema.index_of(id)?;
        match (&self.schema.settings[i].kind, &self.values[i]) {
            (Kind::Choice(n), Value::Choice(c)) => n.get(*c).map(String::as_str),
            _ => None,
        }
    }
    /// Selects a choice option by label; false if no such label.
    pub fn set_choice_label(&mut self, id: &str, label: &str) -> bool {
        let Some(i) = self.schema.index_of(id) else { return false };
        let Kind::Choice(n) = &self.schema.settings[i].kind else { return false };
        match n.iter().position(|x| x == label) {
            Some(c) => {
                self.set(id, Value::Choice(c));
                true
            }
            None => false,
        }
    }
    /// Indices of the options changed since the last call, oldest first.
    pub fn take_changes(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.changes)
    }
    pub fn last_change(&self) -> Option<usize> {
        self.changes.last().copied()
    }
    /// Live widget states: (text drafts, number drafts).
    pub fn cached_states(&self) -> (usize, usize) {
        (self.edits.len(), self.nums.len())
    }
    pub fn is_modified(&self, i: usize) -> bool {
        self.values[i] != self.schema.settings[i].default
    }
    pub fn modified_count(&self) -> usize {
        (0..self.values.len()).filter(|&i| self.is_modified(i)).count()
    }
    pub fn reset_all(&mut self) {
        for i in 0..self.values.len() {
            if self.is_modified(i) {
                self.set(&self.schema.settings[i].id.clone(), self.schema.settings[i].default.clone());
            }
        }
    }
    fn reset_section(&mut self, sec: usize) {
        let schema = self.schema.clone();
        for &i in &schema.sections[sec].items {
            if self.is_modified(i) {
                self.set(&schema.settings[i].id, schema.settings[i].default.clone());
            }
        }
    }
    fn visible(&self, i: usize) -> bool {
        self.schema.settings[i].visible.holds(&self.values)
    }
    /// Writes a typed value from a handler: clamps it, bumps the row, records the change.
    fn write(&mut self, i: usize, v: Value) {
        let v = match (&self.schema.settings[i].kind, v) {
            (Kind::Int { min, max }, Value::Int(x)) => Value::Int(x.clamp(*min, *max)),
            (Kind::Float { min, max, .. }, Value::Float(x)) => Value::Float(OrdF32(x.0.clamp(*min, *max))),
            (Kind::Choice(c), Value::Choice(x)) => Value::Choice(x.min(c.len().saturating_sub(1))),
            (_, v) => v,
        };
        self.values[i] = v;
        self.rev[i] += 1;
        self.changes.push(i);
    }
    /// The text field's model, made from the value on first use. Each edit bumps the row.
    fn edit(&mut self, i: usize) -> &mut TextEdit {
        self.rev[i] += 1;
        let t = String::from_value(&self.values[i]).unwrap_or_default();
        self.edits.entry(i).or_insert_with(|| TextEdit::new(t.as_str()))
    }
    fn num(&mut self, i: usize) -> &mut NumberFieldState {
        self.rev[i] += 1;
        let v = i64::from_value(&self.values[i]).map(|x| x as f64);
        self.nums.entry(i).or_insert_with(|| NumberFieldState::new(v))
    }
}

/// How a view reaches the panel in app state: both ways, since lazily built rows get `&S`.
pub struct Lens<S> {
    pub get: fn(&S) -> &SettingsPanel,
    pub get_mut: fn(&mut S) -> &mut SettingsPanel,
}
impl<S> Clone for Lens<S> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<S> Copy for Lens<S> {}

// ---------------------------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------------------------

/// The whole panel: search field, then either the current tab or every match. Pushes the open
/// dropdown's overlay into `layer`.
pub fn panel<S: 'static>(p: &SettingsPanel, lens: Lens<S>, k: &Kit, layer: &mut Vec<El>) -> El {
    let query = p.query.text.trim().to_owned();
    let mut search = row().w_full().gap(4.0).center_y().child(
        col().grow(1.0).min_w(0.0).child(
            TextInput::new(&p.query)
                .label("Search settings")
                .placeholder(format!("Search {} settings", p.values.len()))
                .leading_icon(k.glyph.search)
                .width(None)
                .on_edit(move |s: &mut S| {
                    let p = (lens.get_mut)(s);
                    p.open_select = None;
                    &mut p.query
                })
                .build(k)
                .key("search"),
        ),
    );
    if !query.is_empty() {
        search = search.child(
            IconButton::new(k.glyph.close)
                .label("Clear search")
                .variant(IconButtonVariant::Ghost)
                .on_press(move |s: &mut S| (lens.get_mut)(s).query = TextEdit::new(""))
                .build(k),
        );
    }
    let body = if query.is_empty() { page_view(p, lens, k) } else { search_view(p, lens, k, &query) };
    if let Some(i) = p.open_select {
        select_for(p, lens, i, Spot::ONLY).build_overlay(k, layer);
    }
    col().key("settings").w_full().grow(1.0).min_h(0.0).gap(8.0).child(search).child(body)
}

/// One tab: its sections as collapsible groups; a folded group builds no rows.
fn page_view<S: 'static>(p: &SettingsPanel, lens: Lens<S>, k: &Kit) -> El {
    let sch = &p.schema;
    let tabs = segments(k, "Settings page", &sch.pages, Some(p.page), &[], move |s: &mut S, i| {
        let p = (lens.get_mut)(s);
        p.page = i;
        p.open_select = None;
    });
    let mut list = col().w_full().gap(2.0).padding(4.0);
    for (si, sec) in sch.sections.iter().enumerate().filter(|(_, x)| x.page == p.page) {
        let rows: Vec<usize> = sec.items.iter().copied().filter(|&i| p.visible(i)).collect();
        let modified = rows.iter().filter(|&&i| p.is_modified(i)).count();
        let open = !p.folded[si];
        let mut trailing = row().gap(6.0).center_y();
        if modified > 0 {
            trailing = trailing.child(
                Button::new(format!("Reset {modified}"))
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut S| (lens.get_mut)(s).reset_section(si))
                    .build(k),
            );
        }
        trailing = trailing.child(Badge::new(rows.len().to_string()).build(k));
        let mut c = Collapsible::new(sec.name.clone(), open).arrow_always().trailing(trailing).on_toggle(move |s: &mut S| {
            let p = (lens.get_mut)(s);
            p.folded[si] = !p.folded[si];
        });
        if open {
            let mut body = col().w_full().gap(6.0).pl(8.0).pb(6.0);
            for &i in &rows {
                body = body.child(memo_row(p, lens, k, i, false));
            }
            c = c.child(body);
        }
        list = list.child(c.build(k));
    }
    col().w_full().grow(1.0).min_h(0.0).gap(8.0).child(tabs).child(
        col().key(format!("page-{}", p.page)).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(list),
    )
}

/// Every visible match across all tabs: the one long list, so the only virtualised one.
fn search_view<S: 'static>(p: &SettingsPanel, lens: Lens<S>, k: &Kit, q: &str) -> El {
    let fold = rune_kit::search::Fold::default();
    let sch = &p.schema;
    let hits: Rc<Vec<usize>> = Rc::new(
        (0..p.values.len())
            .filter(|&i| {
                let st = &sch.settings[i];
                p.visible(i) && [st.label.as_str(), st.section.as_str(), st.page].iter().any(|t| fold.contains(t, q))
            })
            .collect(),
    );
    let count = text(match hits.len() {
        0 => format!("No settings match “{q}”"),
        1 => "1 match".to_owned(),
        n => format!("{n} matches"),
    })
    .font(k.caption())
    .color(k.c.text_muted);
    let (keys, rows, kit) = (hits.clone(), hits.clone(), k.clone());
    let list = col()
        .key("search-rows")
        .w_full()
        .gap(6.0)
        .padding(4.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            hits.len(),
            40.0,
            move |s: &S, j| (lens.get)(s).schema.settings[keys[j]].id.as_str().into(),
            move |s: &S, j| memo_row((lens.get)(s), lens, &kit, rows[j], true),
        )
        .virtual_rows_version(&*hits)
        .virtual_overscan(0.5, 0.25);
    col().w_full().grow(1.0).min_h(0.0).gap(4.0).child(count).child(col().key("search-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(list))
}

/// A row rebuilt only when its option's revision (or its dropdown's open state) changes.
fn memo_row<S: 'static>(p: &SettingsPanel, lens: Lens<S>, k: &Kit, i: usize, in_search: bool) -> El {
    let id = &p.schema.settings[i].id;
    let memo_id = if in_search { format!("q-{id}") } else { id.clone() };
    memo(memo_id, (p.rev[i], p.open_select == Some(i)), || setting_row(p, lens, k, i, in_search))
}

/// The one control size, in the design's points at normal text size: buttons, dropdowns, text
/// fields and switches of choices are this high, with these corners.
pub const CONTROL_H: f32 = 36.0;
pub const CONTROL_RADIUS: f32 = 9.0;
/// From a field's edge to its text.
pub const FIELD_PAD: f32 = 12.0;

/// A design size in points, grown with the text. The kit draws for 13-point text, the design is
/// for 14.
fn px(k: &Kit, v: f32) -> f32 {
    k.text_size(v * 13.0 / 14.0)
}

/// The theme for dropdowns and text fields: the size and outline of a button, on the window's
/// own background (black in the dark theme). The outline is the theme's `elevation.input`.
pub fn fields(k: &Kit) -> Kit {
    let mut f = k.clone();
    let radius = px(k, CONTROL_RADIUS);
    let (h, pad) = (px(k, CONTROL_H), px(k, FIELD_PAD));
    f.metrics.field = Some(rune_kit::FieldMetrics { height: h, large_height: h, padding_x: pad, radius, ..rune_kit::FieldMetrics::kit(k) });
    f.radius.lg = radius;
    // The open list.
    f.radius.md = radius;
    // What a field and a large dropdown write in; as buttons, but not as heavy.
    f.ty.ui_compact = k.ty.ui;
    f.ty.body = k.ty.ui;
    f.c.text_faint = k.c.text_muted;
    f
}

/// A dropdown in the look of [`fields`]. `k` is that theme.
pub fn dropdown(select: Select, k: &Kit, layer: &mut Vec<El>) -> El {
    let select = select.appearance(rune_kit::SelectAppearance::Field).control_size(ControlSize::ExtraLarge);
    trigger_box(select.fill().match_trigger_width().build(k, layer), k)
}

/// The kit's own padding does not grow with the text.
fn trigger_box(e: El, k: &Kit) -> El {
    e.h(px(k, CONTROL_H)).pl(px(k, FIELD_PAD)).pr(px(k, 8.0))
}

/// Where a dropdown stands. The same choice can be on screen twice, and a list opens at the
/// dropdown with its key: each copy needs a key of its own, and only the live one opens.
#[derive(Clone, Copy)]
pub struct Spot {
    /// Goes before the choice's id.
    pub key: &'static str,
    pub live: bool,
}

impl Spot {
    pub const ONLY: Spot = Spot { key: "", live: true };
}

/// A choice as a dropdown, at `spot`.
pub fn choice_at<S: 'static>(p: &SettingsPanel, lens: Lens<S>, id: &str, spot: Spot, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(i) = p.schema.settings.iter().position(|s| s.id == id) else { return text("?") };
    dropdown(select_for(p, lens, i, spot), &fields(k), layer)
}

/// The options of a choice that its panel does not show itself.
pub struct Rest<'a> {
    /// What the dropdown says while the chosen option is not one of them.
    pub name: &'a str,
    /// The options the panel does show.
    pub shown: &'a [usize],
    /// Shown after the chosen one.
    pub note: Option<El>,
}

/// A dropdown with the [`Rest`] of a choice.
pub fn rest_dropdown<S: 'static>(p: &SettingsPanel, lens: Lens<S>, id: &str, rest: Rest, spot: Spot, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(i) = p.schema.settings.iter().position(|s| s.id == id) else { return text("?") };
    let names = p.choices(id);
    let others: Vec<&str> = names.iter().enumerate().filter(|(n, _)| !rest.shown.contains(n)).map(|(_, name)| name.as_str()).collect();
    let chosen = p.get::<usize>(id).and_then(|c| names.get(c)).map(String::as_str).filter(|c| others.contains(c));
    let mut select = select_of(p, lens, i, spot, &others).current(chosen).placeholder(rest.name).label(rest.name);
    if let Some(note) = rest.note {
        select = select.trailing(note);
    }
    dropdown(select, k, layer)
}

fn select_for<S: 'static>(p: &SettingsPanel, lens: Lens<S>, i: usize, spot: Spot) -> Select {
    let st = &p.schema.settings[i];
    let (Kind::Choice(names), Value::Choice(c)) = (&st.kind, &p.values[i]) else { unreachable!("select on a non-choice") };
    select_of(p, lens, i, spot, names).current(names.get(*c).map(String::as_str))
}

/// The dropdown of choice `i` with `offered`, some or all of its options.
fn select_of<S: 'static, N: AsRef<str>>(p: &SettingsPanel, lens: Lens<S>, i: usize, spot: Spot, offered: &[N]) -> Select {
    let st = &p.schema.settings[i];
    Select::new(format!("{}{}", spot.key, st.id), offered)
        .label(st.label.clone()).appearance(rune_kit::SelectAppearance::Field)
        .open(spot.live && p.open_select == Some(i))
        .on_toggle(move |s: &mut S| {
            let p = (lens.get_mut)(s);
            // The other open select's row must redraw closed too.
            if let Some(o) = p.open_select {
                p.rev[o] += 1;
            }
            p.open_select = if p.open_select == Some(i) { None } else { Some(i) };
            p.rev[i] += 1;
        })
        .on_close(move |s: &mut S| {
            let p = (lens.get_mut)(s);
            p.open_select = None;
            p.rev[i] += 1;
        })
        .on_choose(move |s: &mut S, picked: &str, _| {
            let p = (lens.get_mut)(s);
            if let Kind::Choice(names) = &p.schema.settings[i].kind {
                let x = names.iter().position(|n| n == picked).unwrap_or(0);
                p.open_select = None;
                p.write(i, Value::Choice(x));
            }
        })
}

fn fmt_num(v: f64, decimals: usize, unit: &str) -> String {
    if unit.is_empty() { format!("{v:.decimals$}") } else { format!("{v:.decimals$} {unit}") }
}

/// One option row: modified dot, label, and the control its kind calls for.
fn setting_row<S: 'static>(p: &SettingsPanel, lens: Lens<S>, k: &Kit, i: usize, in_search: bool) -> El {
    let st = &p.schema.settings[i];
    let control = match (&st.kind, &p.values[i]) {
        (Kind::Bool, Value::Bool(b)) => Checkbox::new(*b)
            .on_toggle(move |s: &mut S| {
                let p = (lens.get_mut)(s);
                let on = p.values[i] == Value::Bool(true);
                p.write(i, Value::Bool(!on));
            })
            .build(k),
        (Kind::Float { min, max, decimals }, Value::Float(v)) => Slider::new(st.id.clone(), v.0)
            .range(*min..=*max)
            .value_text(fmt_num(v.0 as f64, *decimals, st.unit))
            .fill()
            .on_change(move |s: &mut S, v, _| (lens.get_mut)(s).write(i, Value::Float(OrdF32(v))))
            .build(k),
        (Kind::Int { min, max }, Value::Int(v)) => {
            let shown = p.nums.get(&i).cloned().unwrap_or_else(|| NumberFieldState::new(Some(*v as f64)));
            let mut f = NumberField::new(&shown).label(st.label.clone()).range(*min as f64..=*max as f64).integer().stepper(true);
            if !st.unit.is_empty() {
                f = f.suffix(st.unit);
            }
            f.on_edit(move |s: &mut S| (lens.get_mut)(s).num(i))
                .on_change(move |s: &mut S, v| {
                    if let Some(v) = v {
                        (lens.get_mut)(s).write(i, Value::Int(v as i64));
                    }
                })
                .build(k)
        }
        (Kind::Choice(_), Value::Choice(_)) => select_for(p, lens, i, Spot::ONLY).build_trigger(k),
        (Kind::Text { placeholder }, Value::Text(t)) => {
            let fresh = TextEdit::new(t.as_str());
            TextInput::new(p.edits.get(&i).unwrap_or(&fresh))
                .label(st.label.clone())
                .placeholder(*placeholder)
                .width(None)
                .on_edit(move |s: &mut S| (lens.get_mut)(s).edit(i))
                .on_change(move |s: &mut S, _| {
                    let p = (lens.get_mut)(s);
                    let t = p.edits.get(&i).map(|e| e.text.clone()).unwrap_or_default();
                    p.write(i, Value::Text(t));
                })
                .build(k)
        }
        _ => text("?"),
    };
    let dot = el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent).opacity(if p.is_modified(i) { 1.0 } else { 0.0 });
    let mut label = col().w(150.0).gap(1.0).child(text(st.label.clone()).font(k.ty.text_small).color(k.c.text_muted));
    if in_search {
        label = label.child(text(format!("{} › {}", st.page, st.section)).font(k.caption()).color(k.c.text_faint));
    }
    row().key(st.id.clone()).w_full().gap(8.0).center_y().child(dot).child(label).child(col().grow(1.0).min_w(0.0).child(control))
}

/// One decoration follows the selected cell without moving the focus or hit targets.
pub fn selection(k: &Kit) -> El {
    let hex = |c: &str| rune::color::hex(c).unwrap();
    el().key("indicator").radius(px(k, CONTROL_RADIUS - 3.0))
        .fill(if k.dark { hex("#3a3a40") } else { k.c.bg_base })
        .border(1.0, if k.dark { hex("#4a4a51") } else { k.c.border_strong })
        .lead(rune::Spring::new(0.19, 0.0), rune::Spring::new(0.23, 0.0))
        .inert().a11y_hidden()
}

/// A single moving surface shares the grid with the fixed radio targets. Rune's
/// built-in fill-width mode paints each target independently, so use its headless
/// control to keep keyboard navigation, focus and selection semantics.
pub fn segments<S: 'static>(
    k: &Kit, title: &str, names: &[impl AsRef<str>], selected: Option<usize>,
    help: &[Option<&str>], pick: impl Fn(&mut S, usize) + 'static,
) -> El {
    let ids: Vec<String> = (0..names.len()).map(|i| format!("segment{i}")).collect();
    segments_with_ids(k, title, &ids, names, selected, help, pick)
}

/// [`segments`] whose choices have element keys of their own, for scripts.
pub fn segments_with_ids<S: 'static>(
    k: &Kit, title: &str, ids: &[String], names: &[impl AsRef<str>], selected: Option<usize>,
    help: &[Option<&str>], pick: impl Fn(&mut S, usize) + 'static,
) -> El {
    segments_inner(k, title, ids, names, selected, help, false, pick)
}

/// Like [`segments_with_ids`], sizing each cell proportionally to its label length so longer
/// choices such as `"Grayscale 16"` stay untruncated alongside short labels like `"B&W"`.
pub fn segments_proportional_with_ids<S: 'static>(
    k: &Kit, title: &str, ids: &[String], names: &[impl AsRef<str>], selected: Option<usize>,
    help: &[Option<&str>], pick: impl Fn(&mut S, usize) + 'static,
) -> El {
    segments_inner(k, title, ids, names, selected, help, true, pick)
}

fn segments_inner<S: 'static>(
    k: &Kit, title: &str, ids: &[String], names: &[impl AsRef<str>], selected: Option<usize>,
    help: &[Option<&str>], proportional: bool, pick: impl Fn(&mut S, usize) + 'static,
) -> El {
    use rune_kit::headless::{Segmented, SegmentedItem};
    let inset = px(k, 3.0);
    let h = px(k, CONTROL_H) - 2.0 * inset;
    let mut track = row().w_full().h(h + 2.0 * inset).padding(inset);
    if proportional && !names.is_empty() {
        let tracks: Vec<rune::GridTrack> = names
            .iter()
            .map(|n| rune::GridTrack::fr(n.as_ref().chars().count() as f32 + 3.5))
            .collect();
        track = track.grid_columns(&tracks);
    } else {
        track = track.equal_columns(names.len().max(1));
    }
    let track = track.radius(px(k, CONTROL_RADIUS)).fill(k.c.layer_01);
    let mut track = k.elevate(track, k.elevation.input());
    if let Some(i) = selected.filter(|i| *i < names.len()) {
        track = track.child(selection(k).grid_cell(i).h(h));
    }
    let items = names.iter().enumerate().map(|(i, name)| {
        let active = selected == Some(i);
        let name = name.as_ref();
        let id = ids[i].clone();
        let mut cell = row().key(id.clone()).grid_cell(i).min_w(0.0).h(h).px(3.0).center().radius(px(k, CONTROL_RADIUS - 3.0)).hover_group_pointer()
            .child(text(name).key("label").font(k.ty.ui).truncate()
                .color(if active { k.c.text_base } else { k.c.text_muted })
                .group_color(k.c.text_base).a11y_hidden());
        if let Some(Some(tip)) = help.get(i) {
            cell = cell.help(*tip);
        }
        SegmentedItem::new(id, name).visual(k.focus_ring(cell, 2.0, -2.0))
    });
    Segmented::new("").label(title).selected_opt(selected).container(track).items(items)
        .on_select(move |s: &mut S, i, _| pick(s, i)).build()
}

/// One setting's control on its own, for a hand-laid-out panel: choices as a segmented control
/// when `segmented` (and there are at most four), otherwise a picker; switches for booleans;
/// sliders, number fields and text inputs as in the panel. Every control carries its label for
/// assistive technology.
pub fn control<S: 'static>(p: &SettingsPanel, lens: Lens<S>, id: &str, segmented: bool, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(i) = p.schema.index_of(id) else { return text(format!("unknown setting {id}")) };
    let st = &p.schema.settings[i];
    match (&st.kind, &p.values[i]) {
        (Kind::Bool, Value::Bool(b)) => {
            // One keyboard and pointer target. A growing label pins the track to the trailing edge.
            let (w, h) = (k.text_size(32.0), k.text_size(18.0));
            let inset = k.text_size(2.0);
            let d = h - 2.0 * inset;
            let off = k.c.border_muted.mix(k.c.text_base, 0.13);
            let fill = if *b { k.c.text_base } else { off };
            let track = row().key("control").w(w).h(h).radius(h / 2.0).fill(fill)
                .group_fill(fill.mix(if *b { k.c.bg_base } else { k.c.text_base }, 0.12))
                .motion(k.motion.control);
            let knob = el().key("thumb").w(d).h(d).absolute(if *b { w - inset - d } else { inset }, inset)
                .radius(d / 2.0).fill(if *b { k.c.knob_on } else { k.c.knob })
                .lead(rune::Spring::new(0.15, 0.0), rune::Spring::new(0.20, 0.0));
            let content = row().w_full().min_h(k.text_size(26.0)).gap(10.0).center_y().radius(5.0).hover_group_pointer()
                .child(text(st.label.clone()).font(k.ty.text_small_medium).color(k.c.text_base)
                    .w(0.0).grow(1.0).wrap().a11y_hidden())
                .child(track.child(knob).a11y_hidden());
            let control = rune_kit::headless::Switch::new(*b, content)
                .label(st.label.clone())
                .on_toggle(move |s: &mut S| {
                    let p = (lens.get_mut)(s);
                    let on = p.values[i] == Value::Bool(true);
                    p.write(i, Value::Bool(!on));
                }).build();
            k.focus_ring(control, 2.0, 2.0).key(st.id.clone())
        }
        (Kind::Choice(names), Value::Choice(c)) if segmented && names.len() <= 4 =>
            segments(k, &st.label, names, Some(*c), &[], move |s: &mut S, x| {
                (lens.get_mut)(s).write(i, Value::Choice(x));
            }).key(st.id.clone()),
        (Kind::Choice(_), Value::Choice(_)) => dropdown(select_for(p, lens, i, Spot::ONLY), &fields(k), layer),
        (Kind::Text { placeholder }, Value::Text(t)) => {
            let fresh = TextEdit::new(t.as_str());
            TextInput::new(p.edits.get(&i).unwrap_or(&fresh))
                .label(st.label.clone())
                .placeholder(*placeholder)
                .width(None)
                .on_edit(move |s: &mut S| (lens.get_mut)(s).edit(i))
                .on_change(move |s: &mut S, _| {
                    let p = (lens.get_mut)(s);
                    let t = p.edits.get(&i).map(|e| e.text.clone()).unwrap_or_default();
                    p.write(i, Value::Text(t));
                })
                .build(&fields(k))
        }
        _ => setting_row(p, lens, k, i, false),
    }
}
