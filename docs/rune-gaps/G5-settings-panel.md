# G5: Widget-state boilerplate for large option sets: settings-panel generator

**Status: done (2026-12-10).** The design is prototyped in `spikes/rune-settings-g5/` and shows all 200 `scan_core::ui` options with no per-widget state in the app. It follows G1's measured rules (`G1-panel-hitch.md`, Recommendation).

**Recommendation: an app-side crate, not a fork change.**

## Root cause
rune-kit widgets are controlled. The app owns each widget's model and hands the widget a lens back to it:
- `TextInput::new(&TextEdit).on_edit(Fn(&mut S) -> &mut TextEdit)` (`crates/rune-kit/src/controls/text_input/input.rs:98,281`)
- `NumberField::new(&NumberFieldState).on_edit(..)` (`controls/number_field/mod.rs:108,382`)
- `Select::open(bool)` / `open_state(&SelectState, lens)` (`overlays/select.rs:321,349`)

So `spikes/rune-viewer` needed parallel `edits`/`nums` vectors, `open_select` and `groups_open`, plus a manual re-sync in `poll` when values changed from code. This is a deliberate design choice in rune, not a bug. Nothing in the fork needs to change: a component that owns the state for a whole option set hides it.

Prior art inside rune:
- `rune-knobs` already builds a panel from a schema through `lens: fn(&mut S) -> &mut Knobs` (`crates/rune-knobs/src/view.rs:46`). It is f32-only and a dev tool, so we copy the pattern rather than the crate.
- `Select::build_trigger`/`build_overlay` (`select.rs:479,593`) exist precisely for triggers inside `memo` subtrees.
- `rune_kit::search::Fold` does Unicode-aware matching for the search field.

## Design (as built: `spikes/rune-settings-g5/src/settings.rs`)

### Schema: one description per option
```rust
Setting::new(id, label, page, section, Kind::Int { min: 0, max: 100 })
    .unit("dpi")                       // NumberField suffix / slider value text
    .default(Value::Int(300))          // else the kind's midpoint / false / first choice / ""
    .visible(Rule::On(enable_index))   // Always | On(i) | Equals(i, Value) | Custom(fn(&[Value]) -> bool)
let schema = Schema::new(settings);    // pages (tabs) and sections in order of first appearance
```
- `Kind`: `Bool | Int{min,max} | Float{min,max,decimals} | Choice(Vec<&str>) | Text{placeholder}`.
- `Value` is typed. Typed reads: `panel.get::<f32>(id)`, plus `FromValue` for `bool`/`i64`/`f32`/`usize`/`String`.
- Rules are declarative, so they can be listed, saved and checked. `Custom` is the escape hatch.

### State ownership
One struct in app state holds everything, reached through a `Lens`:
```rust
struct App { panel: SettingsPanel, .. }
const LENS: Lens<App> = Lens { get: |s| &s.panel, get_mut: |s| &mut s.panel };
// view:
settings::panel(&s.panel, LENS, &kit, &mut layer)
```
`SettingsPanel` holds:
- the values;
- a per-option revision counter `rev[i]`;
- `edits: HashMap<usize, TextEdit>` and `nums: HashMap<usize, NumberFieldState>`;
- `open_select: Option<usize>`, the current page, folded sections, and the query `TextEdit`;
- a change log.

**Widget state is a cache.** A field with no cached state displays a temporary model built from its value. Its `on_edit` lens creates the real one on the first edit. Memory grows with the fields touched (the demo shows "1 text, 1 number draft" after editing two fields), not with the schema.

### Data flow
- **User edit:** the handler calls `lens.get_mut(s).write(i, typed)`. This clamps to the kind's range, sets the value, bumps `rev[i]` and appends `i` to the change log. The app reacts by draining `panel.take_changes()` (or reading `last_change()`).
- **Edit lenses** (`edit(i)`, `num(i)`) also bump `rev[i]`, so the memoised row redraws its caret and draft.
- **Code-side write:** `panel.set(id, v)` drops that option's cached draft and then calls `write`. The field shows the new value at once, so the app never re-syncs anything. Values are private, so nothing can bypass this. `reset_all` and the per-section "Reset n" buttons use the same path.
- **Rendering (G1 rules):**
  - **Tabs:** options are paged by `Setting::page`, with a `SegmentedControl` on top. scan-core's 6 groups give 29–40 options per tab. Each tab has its own scroll key, so it keeps its own scroll position.
  - **Collapsible sections:** a folded section builds no rows. The header shows the visible-row count, and a ghost "Reset n" button when something in it is modified.
  - **Every row is memoised:** `memo(option id, (rev[i], open_select == Some(i)), ..)`. Handlers capture the schema index, which is stable because the schema never reorders.
  - **Dropdowns:** the row builds only `Select::build_trigger`. `panel()` adds `build_overlay` at the root for the one open select. Opening a select also bumps the previously open one's revision, so its row redraws as closed.
  - **Search:** a non-empty query switches to a flat list of every visible match across all tabs, with a "Page › Section" caption under each label. It is the only long list, so it alone uses `virtual_rows` with `virtual_rows_version(&hits)` and `virtual_overscan(0.5, 0.25)`. Its memo ids are prefixed `q-` because the row content differs from the tab view.
- **Row look:**
  - a modified dot (accent colour when the value isn't the default);
  - a 150 pt muted label (the part after the section prefix, e.g. "Amount" under "Sharpen");
  - then the control: Checkbox, Slider, NumberField with stepper and unit, Select trigger, or TextInput.

### The scan-core adapter (`main.rs::schema`)
`scan_core::ui::OptionSpec` is flat (key, group, label, kind), so the demo derives the richer schema from it:
- **Sections** come from label prefixes shared by ≥3 (or a first word shared by ≥4) options in a group; the rest go to "General", placed first.
- **Units** come from keywords: dpi, s, °, EV, %, MB.
- **Rules:** each "… enable" option hides the rest of its section while it is off. Sharpen, Grain reduction and JPEG start enabled.

In the real app the schema is written as data, one `Setting` per option, so this heuristic disappears.

## Prototype status and verification
- **Build:** release with rune's `tooling` feature, `cargo build -j 6`. The only warnings were for unused API, now allowed. The target dir has since been deleted; rebuild with `cargo build --release -j 6` in the spike folder.
- **Verified headlessly with `--snap` and `--script`** (no timed benchmarks):

| Screenshot | What it shows |
|---|---|
| `spikes/screenshots/g5-settings.png` | Input tab, 29-option General section, dpi suffixes, memoised rows. rune's own report: **398 layout nodes on the first frame**, against 1,916 for the spike's whole-list panel (CPU frame time not measured). |
| `spikes/screenshots/g5-settings-output.png` | Script: switch to Output, then "Set 10 from code". JPEG › File name shows "preset 1" with no re-sync code. Visibility rules leave TIFF/PDF/RAW showing only "Enable", while JPEG (enabled) shows all 6. Modified dots and "Reset 2" appear. |
| `spikes/screenshots/g5-settings-search.png` | Typing "gamma": "4 matches" across Color › Red/Green/Blue/Infrared in the virtualised list, with a clear button. |
| `spikes/screenshots/g5-settings-edit.png` | Typing "abc" into Author and pressing a stepper's "+": both write back (modified dots, "Reset 1", "Last change: Output › JPEG › Quality = 51 %"). Widget state held: 1 text and 1 number draft. |

- **Not checked:** opening a dropdown and picking from it in a script. The trigger/overlay split is the same code G1 measured.
- **Known cosmetic issue:** a Slider's `value_text` isn't drawn without a visible label. This was already the case in rune-viewer, so the numeric value of float rows is currently not shown. Fix it in the crate by drawing the value text ourselves, or by using a NumberField with scrub (see G7).

## Code-size comparison (non-blank lines)
| | rune-viewer (hand-written) | With the generator |
|---|---|---|
| Options UI in the app | **~90**: `option_row` + `options_panel` 67, state fields 6, init 10, re-sync in `poll` 7 | **4**: one field, the `LENS` const, `SettingsPanel::new(schema)`, the `settings::panel(..)` call |
| Schema | `scan_core::ui` (shared) | the same, plus a 52-line adapter (heuristic sections, units and rules; replaced by plain data in the real app) |
| Reusable generator | n/a | **491** (`settings.rs`, docs included) |
| Features | flat collapsible groups only | tabs, sections, search-all, units, visibility rules, modified markers, per-section and global reset, code-side `set` that updates fields, typed reads, change log |

## Recommendation
**Make it an app-side crate (`scan-settings`) on top of rune + rune-kit.** It needs nothing private: the lenses, `memo`, `virtual_rows`, the split Select and `search::Fold` are all public. The scanner-specific parts belong to the app: units, rules, ini-style persistence by option id, and presets (later).

Next steps for the crate:
1. Show float values: draw the value text, or use a scrubbable NumberField (G7).
2. Add an optional help line per option, shown as a tooltip and searched by the filter.
3. Add an `enabled` rule (greyed out) next to `visible`.
4. Save and load values by id.
5. Highlight search matches using `Fold::find` ranges.

Fork follow-ups, only if wanted later:
- (a) Animated section folding: Collapsible doesn't animate, and an insertion transition would also fire when virtual rows mount on scroll.
- (b) G1's "reused memo skips flatten/paint" item.
