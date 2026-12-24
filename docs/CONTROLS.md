# ShinScan — Canonical Control Inventory

One section, one job: **Crop and straighten** is the shape, **Clean up** is dirt and marks, **Light and color** is how light, dark and colored the page is, **Page layout** is the sheet. Every change can be switched off and on again without losing its settings.

Rule: **Every setting or action has ONE canonical UI home and ONE state mutation path.** Before adding a control, check this table so we never introduce duplicated knobs or diverging handlers.

| Control / Action | State Owned By | Canonical Location | Notes / Shortcuts |
|---|---|---|---|
| Scanner picker & Refresh | `State.device` / `jobs::discover` | **Scanner button** (top bar) → scan settings (`OpenMenu::Scan`) | The button shows scanner, source and resolution. The test scanner shows only with `SHINSCAN_DEMO` |
| Source, Detail (scan resolution), Bit depth, Auto-feed, Skip blank | `State.panel` (`input.*`) | **Scanner button** → scan settings | Acquisition only (always captures Color when supported; valid per-profile combinations); never mutates pages. The first-scan block on an empty canvas shows the same source and detail controls, with keys of their own (`first.`), so a list opens at the copy that was pressed |
| Scan page / Stop | `State.busy` / `jobs` | **Top bar** | `Ctrl+Enter`, `Esc`; also in the first-scan block |
| Export & Export dialog (Pages, File type, Quality, Advanced: resolution / color / PDF images / JPEG quality / darkness, Save to for one export) | `State.export_opts`, `State.export_flow`, `doc::export` | **Top bar** (all pages) and the **selected page's card** (that page) → `ActiveModal::ExportDialog` | `Ctrl+E` / `Ctrl+S` (all), `Ctrl+Shift+E` (page), `Enter` (export, in the dialog), `Esc` (cancel active export); default quality `Full quality` (lossless). One PDF or one per page is remembered |
| Pages (select, drag reorder, turn, duplicate, remove) | `State.pages`, `State.selection` | **Pages panel** (left); the buttons are on the selected page's card. The only place to turn a page: ShinScan does it once after the scan, without a switch | `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+D`, `Delete`, `Alt+Arrows` |
| Copy page image | `desktop::copy_page` | **Page right-click menu** | `Ctrl+C` while the pages panel has focus; copies what an export would contain |
| Page right-click menu | `desktop::page_menu` | **Pages panel**, on a page | Shortcut only: apart from Copy, every entry calls the function its button calls |
| Moving the page | `State.view`, `State.hand` | **Canvas** | Drag; with a tool open, hold `Space` and drag. There is no Move button |
| Before / After toggle, Split with its divider | `State.compare` (`before::Look`), `State.divider`, `State.before` (`before.rs`) | **Canvas tool bar** | `\` flips between Before and After, `Esc` goes back to After; double-click centers the divider. Before is the same page without cleanup, filters, marks and color, at the same size and place; crop, straightening and turns stay, redactions stay black |
| Show image bounds | `State.show_bounds` | **Canvas tool bar** | Disabled when the whole page is one image: there is nothing to outline. The bar is only for viewing: nothing in it changes the page |
| Crop by hand | `CanvasTool::Crop`, `Page.crop` | **Crop and straighten** | `Enter`, `Esc`. On an uncut scan the box starts around what was found |
| Items on page (Split into several pages / Keep as one page) | `State.multi_items` | **Document type** | Flatbed unedited pages only; every scan with several items shows them numbered first, new or reopened; cards, passports and receipts have their type; nothing splits before **Split into N pages**, and **Undo split** goes back to the items. **Keep as one page** leaves the scan whole and gives it its type. Choosing an item's type looks for its edges again. **Add an item** takes a box drawn around something missed, **×** leaves one out |
| Two items on one sheet (Scan other side / Put pages on one sheet / Turn / Swap / Separate) | `Page.sides`, `State.other_side` | **Document type** | Same-size items that fit one above the other, wherever their pages are: each is a small picture to pick, also when there is only one; the first page goes on top. A card on a whole scan is offered too and is cut out first. Other side needs the flatbed. Crop, marks and redactions on the joined page must be undone before its items change |
| Document type / Set up as the recognized type / Clear | `Page.kind`, `Page.opts`, `Page.manual` | **Document type** | The only place that asks about what was recognized, and it says what setting up will do; nothing is asked on the picture. **Clear type** brings the scan back as it came, unless a sheet was chosen by hand. The type card opens the gallery; preserves `Page.manual` overrides |
| Crop edges, Straighten | `Page.opts` + `Page.manual` | **Crop and straighten** | Item geometry only; turns run before sheet placement. Without a type, Crop edges cuts at the edges of what was recognized. Centering has no switch; pages saved with it keep it until **Reset** |
| Output size (A4, A5, Item size, Presets, Custom) | `Page.opts.paper` | **Page layout** | Only sheet selector in the app |
| The image covers (`Just the item` / `The whole sheet`), Orientation, Position | `Page.opts.sheet_mode`, `sheet_orientation`, `sheet_align` | **Page layout** | Synchronous `PageEdit` |
| Manual cleanup tools (Heal, Eraser, Rectangle, 4 corners, Radius, Undo, Clear) | `CanvasTool::Brush`, `Page.marks` | **Clean up** | `Ctrl+Z`, `[`, `]`, `Esc` |
| Redact: Black out an area, list (hover highlight, remove) | `CanvasTool::Redact`, `Page.redactions` | **Clean up** | `Ctrl+Z`, `Esc` |
| Whiten paper, Remove dust and hairs, Rust & stains | `Page.opts` + `Page.manual` | **Clean up**. Whiten paper never changes ink or colors | Synchronous `PageEdit` |
| Darken text | `Page.opts` + `Page.manual` | **Light and color** | Synchronous `PageEdit` |
| Filters: Descreen, Grain & noise, Sharpen | `Page.opts.filters` + `Page.manual` | **Clean up** | Synchronous `PageEdit` |
| Histogram + draggable Black/Grey/White markers | `Page.tone` (`black`, `gamma`, `white`) | **Light and color** → Advanced | Shares `ToneEdit` with Tone sliders |
| Color mode (Color / Grayscale) | `Page.opts.color` + `Page.manual` | **Light and color** | Synchronous `PageEdit` |
| Crop by hand on / off | `Page.crop`, `Page.crop_aside` | **Crop and straighten** | Only there once a box was drawn; keeps the box while off |
| Edits by hand on / off | `Page.marks`, `Page.marks_aside` | **Clean up** | Only there once something was healed or erased; keeps them while off. Black boxes have no switch on purpose: they are only removed one by one |
| Brightness and tint on / off | `Page.tone_aside` | **Light and color** | Only there once something is changed. Keeps the settings while off; also exported off |
| Auto, Clear, Brightness | `Page.tone.levels`, `Page.tone.exposure` | **Light and color** | All that shows at first; the histogram, samplers, tone sliders and curve are under its **Advanced** |
| Black / Gray / White samplers | `Page.tone.levels`, `CanvasTool::Sample` | **Light and color** → Advanced | **Only** home for samplers. Over the page the pointer is an eyedropper filled with the shade it picks (`Sampler::pointer`) |
| Tone sliders: Black point, White point, Midtones | `Page.tone` | **Light and color** → Advanced | Enforces `black <= white - 0.02` via `ToneEdit` |
| Tone curve (RGB / R / G / B + Reset) | `Page.tone.curve`, `channel_curves` | **Light and color** → Advanced | Synchronous `ToneEdit` |
| Film: Negative invert, Pick film base, Density range | `Page.tone` | **Light and color** | Shown for film or inverted pages |
| Reset / Use on all pages | `PageEdit::ResetSection`, `PageEdit::CopySection` | **Foot of each section** except Document type | Only that section's settings. A dot marks a changed section. Hand crops, marks and redactions are never copied; the sheet mode only when it was chosen by hand |
| Appearance (System / Light / Dark), Text size, Adjustments panel (`Icon bar` / `Tabs` / `List`) | `State.appearance`, `State.inspector_style` | **Settings** (bottom bar) → Appearance | `ActiveModal::Settings`; persisted via `prefs.rs` |
| Export folder, File name | `State.panel` (`output.*`) | **Settings** → Saving | — |
| Keep originals, Originals folder / Reveal / Retry / Save elsewhere | `State.panel` (`output.*`), `State.original_saves` | **Settings** → Originals | Verified into a dedicated archive; failed saves stay pinned and also show in the bottom bar |
| Default recipe for new pages | `prefs.rs` | **Settings** → New pages | — |
| Version, author, project page | `Cargo.toml` (`version`, `authors`, `repository`) | **Settings** → About | The only place in the window with the logo |
| Restore a skipped blank page | `State.skipped_blanks` | **Pages panel**, under the list | Shown only when there is one |
| Open: **Choose files** (images and PDFs from anywhere), and the earlier scans: folders of originals, their raw scans, the pages made from them (**Open scan** opens a scan as it was left, or like a new one), Show in folder | `State.earlier`, `earlier.rs`, `jobs` | **Pages panel** (+) → `ActiveModal::Earlier` | `Ctrl+O`, again in the dialog for **Choose files**; `Enter` (open, in the dialog); also in the first-scan block, or drop files on the window |
| Width of the page list | `State.pages_w` (saved; `None` is the default, 216 pt) | **Edge of the Pages panel** (`pages-grip`) | Drag, double-click for the default; 132 to 400 pt, less in a small window |
| Zoom (− / % / + / Fit) | `State.view` | **Canvas tool bar** | `Ctrl+0`, `Ctrl+1`, `Ctrl+=`, `Ctrl+-`; in a narrow canvas % and Fit give way |
