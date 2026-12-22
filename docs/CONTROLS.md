# ShinScan — Canonical Control Inventory

Rule: **Every setting or action has ONE canonical UI home and ONE state mutation path.** Before adding a control, check this table so we never introduce duplicated knobs or diverging handlers.

| Control / Action | State Owned By | Canonical Location | Notes / Shortcuts |
|---|---|---|---|
| Scanner picker & Refresh | `State.device` / `jobs::discover` | **Scan** (top) | — |
| Source, Scan resolution, Bit depth, Auto-feed, Skip blank | `State.panel` (`input.*`) | **Scan** | Acquisition only (always captures Color when supported; valid per-profile combinations); never mutates pages |
| Capture presets (select / save / update / remove) | `State.purpose`, `State.own_purposes` | **Scan** | Acquisition settings only |
| Scan page / Cancel / Open files / Preview | `State.busy` / `jobs` | **Scan** (bottom) | `Ctrl+Enter`, `Esc`, `Ctrl+O`, `Ctrl+P` |
| Export & Export dialog (Scope, Format, PDF images, Output resolution, Color & depth) | `State.export_opts`, `doc::export` | **Top bar** → `ActiveModal::ExportDialog` | `Ctrl+E` / `Ctrl+S` (all), `Ctrl+Shift+E` (page), `Esc` (cancel active export); defaults `Lossless` + `Original` + `Match page` |
| Pages strip (select, drag reorder, turn, move, duplicate, delete) | `State.pages`, `State.selection` | **Pages panel** | `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+D`, `Delete`, `Alt+Arrows` |
| Copy page image | `desktop::copy_page` | **Page right-click menu** | `Ctrl+C` while the pages panel has focus; copies what an export would contain |
| Page right-click menu | `desktop::page_menu` | **Pages panel**, on a page | Shortcut only: apart from Copy, every entry calls the function its button calls |
| Canvas tools: Move, Manual cleanup, Redact, Crop/Scan area, Before/After | `State.tool`, `State.compare` | **Canvas tool rail** (left) + floating **Compare bar** (`Flip` / `Split` / `Side by side`) | `Esc`, `Enter`, `\`, `Ctrl+Z` (undo) |
| Items on page (One item / Several / Split) | `State.multi_items` | **Identify** | Flatbed unedited pages only; cards are preset to `ID or bank card`; a scan of only cards splits by itself, with **Undo split** |
| Two items on one sheet (Scan other side / Put pages on one sheet / Turn / Swap / Separate) | `Page.sides`, `State.other_side` | **Identify** | Same-size items that fit one above the other; other side needs the flatbed. Crop, marks and redactions on the joined page must be undone before its items change |
| Document type / All types / Clear / Restore defaults | `Page.kind`, `Page.opts`, `Page.manual` | **Identify** | Preserves `Page.manual` overrides |
| Upright, Crop edges, Straighten, unframed Center | `Page.opts` + `Page.manual` | **Crop and rotate** | Item geometry only; turns run before sheet placement |
| Output size (A4, A5, No frame, Presets, Custom) | `Page.opts.paper` | **Page layout** | Only sheet selector in the app |
| PDF & canvas mode (`Embed on sheet` / `Blend onto white`), Orientation, Position | `Page.opts.sheet_mode`, `sheet_orientation`, `sheet_align` | **Page layout** | Synchronous `PageEdit` |
| Show image bounds (red PDF outline) | `State.show_bounds` | **Page layout** | Draws red 2px stroke around exported raster bounds on canvas |
| Manual cleanup tools (Heal, Eraser, Box, 4 corners, Radius, Undo, Clear) | `CanvasTool::Brush`, `Page.marks` | **Clean up** | Tool rail button opens this |
| Clean paper, Dust & specks, Rust & stains, Grayscale, Strength | `Page.opts` + `Page.manual` | **Clean up** | Synchronous `PageEdit` |
| Filters: Descreen, Grain & noise, Sharpen | `Page.opts.filters` + `Page.manual` | **Clean up** | Synchronous `PageEdit` |
| Histogram + draggable Black/Grey/White markers | `Page.tone` (`black`, `gamma`, `white`) | **Light and color** | Shares `ToneEdit` with Tone sliders |
| Redactions list (hover highlight, remove) | `Page.redactions` | **Light and color** | Shown when redactions exist |
| Color: Auto, Reset, White / Grey / Black samplers | `Page.tone.levels`, `CanvasTool::Sample` | **Light and color** | **Only** home for samplers (removed from tool rail) |
| Tone sliders: Brightness, Black point, White point, Midtones, Reset all, Copy to all | `Page.tone` | **Light and color** | Enforces `black <= white - 0.02` via `ToneEdit` |
| Tone curve (RGB / R / G / B + Reset) | `Page.tone.curve`, `channel_curves` | **Light and color** | Synchronous `ToneEdit` |
| Film: Negative invert, Pick film base, Density range | `Page.tone` | **Light and color** | Shown for film or inverted pages |
| App settings: Tools panel (`List` / `Tabs` / `Icon bar`), Appearance, Text size, Default recipe, Folder, File name, Keep originals, Originals folder / Reveal / Retry / Save elsewhere / Restore blank | `State.panel` (`output.*`), `State.original_saves`, `State.skipped_blanks` | **Status bar → Settings popover** | Persisted via `prefs.rs`; originals verified into dedicated archive; failed saves stay pinned with **Retry** and **Save elsewhere** |
| Zoom (− / % / + / Fit) & Appearance (System / Light / Dark) | `State.view`, `State.appearance` | **Status bar** | `Ctrl+0`, `Ctrl+1`, `Ctrl+=`, `Ctrl+-` |
