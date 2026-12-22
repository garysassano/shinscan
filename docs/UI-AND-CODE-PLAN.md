# UI and code improvement plan

Written 2026-12-21 against `2fbdf9a`. Mockup: [ShinScan redesign](https://claude.ai/artifact/X9LfQrxo1KgGhFDFHmLw5r) (editing in all three panel styles, first scan, settings, export).

**Design rule:** the frame never moves. Top bar, pages, canvas tools, panel and status bar keep their size and position in every state and layout. Only what is inside a region changes.

Findings marked *(read)* come from reading the code and have not been measured or reproduced.

## Done

- **Top bar height.** It was 48 pt with the scanner controls on top and 44 pt with the sidebar. Every layout now uses `layouts::HEADER_H`, and preflight fails if the bar height or canvas top differs between the panel styles.
- **Scanner controls are on top only** (decided 2026-12-21). The sidebar is gone. The three panel styles stay as a choice: List, Tabs and Icon bar.
- **Rune updated** from `f10c0374c` to `ebcbdc9dd`, and these features adopted:
  - The window shows its contents 38 ms after start instead of 221 ms (`cpu-boot`, median of 5 launches).
  - Scanning and exporting keep the display on. Checked with a real flatbed scan and a real 6-page feeder scan.
  - The taskbar button shows progress, and flashes when work ends while another window is in front.
  - Right-click menu on a page, with a new "Copy image" (also Ctrl+C in the pages panel).
  - When Windows runs low on memory, pages that can be reloaded are dropped from memory.
- **The redesign** (2.1 to 2.5, 2.7, plus 1.3, 3.3 and the first half of 1.4): Settings as a dialog, recovery where the problem happens, one canvas tool bar, scan settings under the scanner button, five named sections with Reset and Use on all pages, and the first-scan screen. Left for later: the Export dialog (2.6), Undo (3.1 and 1.2) and precise crop (2.8).
- **Small icon.** The rim was under half a pixel wide and broke into dashes. Sizes below 64 px now have their own drawing (`shinscan-small.svg`), and the top bar draws it at the exact pixel size.

## 1. Fix first: bugs and data safety

| # | Problem | Where | Fix |
|---|---|---|---|
| 1.1 | **Leftover temporary files are never cleaned up on Windows.** `pid_is_alive` returns true for every process except 0, so files left by a crash stay in the Originals folder and session cache. Its unit test fails on Windows, which also stops the full preflight. | `capture.rs:606`, used at `:558` and `:582` | Ask Windows whether the process exists. Compare start times too, since process IDs get reused. Keep the file whenever the answer is uncertain. |
| 1.2 | **Removing a page can't be undone.** Neither can Reset all, Copy to all, Apply size to all, or any crop, clean-up or tone change. Ctrl+Z only covers brush marks and redactions. | `doc.rs:731`, `page_state.rs:493`, `ui.rs:131` | One undo history for the document (see 3.1). |
| 1.3 | **Presets can't be created.** The save dialog exists, but only a test opens it. The preset list shows only if a preset already exists. | `purposes.rs`, `ui.rs:464` | Add "Save as preset…" to the capture settings. |
| 1.4 | **The Settings contents are built on every redraw, even when closed.** That includes listing the whole export folder to work out the next file name, on the UI thread. A large or network folder could make zooming stutter. *(read)* | `ui.rs:532` via `status_bar`; `jobs.rs:1644` | Build the contents only when open. Work out the name on a worker when the folder or pattern changes. |
| 1.5 | **Samplers and Auto change the tone directly**, bypassing `edit_tone`, which `SPEC.md` says must handle every tone edit. | `lib.rs:698`, `lib.rs:739` | Add `ToneEdit::SetLevels` and `ToneEdit::SetFilmBase`. Needed before 3.1. |
| 1.6 | **A nearly blank feeder sheet keeps the feeder's full 14-inch length.** It gets the type "Raw", which skips the A4 frame. Seen with sheet 3 of the feeder test: the page came out 2550 × 4200 px instead of A4. | type choice for blank pages; `jobs.rs` `trim_padding` | Cut the page at the paper's length when the rows past it hold nothing, whatever the type. |

## 2. UI and UX

| # | Today | Proposed |
|---|---|---|
| 2.1 Settings | One long popover mixes layout, theme, page defaults, folders and recovery buttons. | A dialog with five sections: Appearance, Saving, Originals, New pages, Shortcuts. Layouts are picked from small pictures. |
| 2.2 Recovery | "Restore blank page", "Retry failed" and "Save elsewhere" are hidden in Settings. | Show them where the problem happens: under the page list, and in a message that stays until handled. |
| 2.3 Canvas tools | Icons only, in the top bar. They shift sideways between layouts, and move to the canvas in Icon bar mode. | One labelled tool bar at the bottom of the canvas in every layout, with zoom beside the tools. |
| 2.4 Next scan | Settings share the right panel with page edits, so the panel changes meaning after the first scan. | The scanner button shows source and resolution, and opens the scan settings below it. The right panel is only for the page. |
| 2.5 Adjustments | Tabs read "Cap", "ID", "Clean". "Apply to all" exists for some sections, with different wording and positions. | Five named sections with a dot where you changed something. "Reset" and "Use on all pages" stay at the bottom of each. |
| 2.6 Export | With several pages you choose the scope in a menu, then again in the dialog. Six encodings are always visible. | One dialog: pages, file type, three quality choices, folder. Exact resolution and color sit behind one button. |
| 2.7 First scan | An empty canvas with one line of text. | Source, resolution, Scan and Open files in the middle of the canvas. |
| 2.8 Crop | On/off switches and a hand crop. | Add an exact angle (0.05° steps) and edge trims in mm, as asked for in `DESIGN.md`. |

The mockup shows all three panel styles. Only the panel's contents differ, so each new control has to be checked in three places instead of six.

### Rune features to add with the redesign

| Feature | Why not yet |
|---|---|
| **Drag a page out** to Explorer or an email (`El::drag_out`) | It would replace dragging to reorder. Both can work together, but the page list's drag code has to be rewritten first. |
| **Print** (`rune::print`) | Rune's own notes say the print dialog was never tried on a real printer. Needs a printed test. |
| **Free graphics memory while minimized** (`release_gpu_when_minimized`) | The page has to be sent to the graphics card again when the window returns. Needs a test with a large scan. |

Looked at and left out: `partial-damage` (measured, no difference, because ShinScan rarely redraws), notifications (they need an installed app identity), and media, web, spelling and macOS features.

## 3. Code structure

| # | Change | Why |
|---|---|---|
| 3.1 | **Document history.** Record page edits, order, removals and "all pages" actions as undoable steps. Merge slider drags into one step. Removed pages must keep their capture alive while they can be restored, within the memory budget. | Enables 1.2 and the Undo button. The riskiest item, because it touches capture eviction. |
| 3.2 | **Split `State`** (84 fields) into document, scanner, view and saving parts. Split the 487-line `handle` into one function per event. | Most features now touch `lib.rs`. |
| 3.3 | **Shared layout sizes.** The status bar height (34) is still written separately in `layouts.rs` and `ui.rs`. | The same kind of duplicate caused the top bar bug. |
| 3.4 | **Build only open sections.** List mode builds all five section bodies on each redraw, then discards the closed ones. *(read)* | Less work per redraw. |
| 3.5 | **Save preferences on change.** `poll` builds a full copy of the preferences each time just to compare it. *(read)* | Less idle work. |
| 3.6 | **Automatic checks on GitHub.** The repository has none. Run the workspace tests on Windows for every push. | Would have caught 1.1. |

Measure 1.4, 3.4 and 3.5 with a large folder and 50 pages before and after. Drop any that make no visible difference.

## Order

1. **Fixes:** 1.1, 1.3, 1.4, 1.5, 1.6 and 3.6. Small and independent.
2. **Frame:** 2.1, 2.2, 2.3 and 3.3, once the mockup is agreed.
3. **Undo:** 3.1, then 1.2.
4. **Flows:** 2.4 to 2.7.
5. **Precision and cleanup:** 2.8, 3.2, 3.4 and 3.5.

Update `CONTROLS.md` in the same commit as any control that moves, and extend preflight for each new screen.
