# ShinScan UI evaluation and implementation · 12–13 December 2026

**13 December** · [Page state and receipt straightening](#page-state-and-receipt-straightening) · [Identify](page-state/identify.png) · [Crop and rotate](page-state/crop.png) · [Custom size](page-state/custom.png) · [Example state log](page-state/pages.jsonl)

**Current build.** [Watch the new control transitions](motion/controls/controls.mp4) or [read the motion notes](#motion-across-controls). [Scan first, identify afterward](#scan-first-identify-afterward) covers the new workflow, including [multiple items](identify/pair.png) and the [document type gallery](identify/gallery.png). [Manual cleanup, the new size gallery and stronger active tabs](#manual-cleanup-and-paper-sizes) are in the latest build. The workspace labels now stay in place when pressed, A4 is centered, Pages opens along the bottom, and the status bar carries scanning progress and the appearance menu. The user authorized implementation after the original evaluation. The [earlier findings](#original-evaluation) below document what led to the changes.

[Input type and output size](#input-type-and-output-size) · [Watch the moving selection](motion/flow.mp4) · [Earlier screenshots](#verification-for-the-preset-changes) · [ADF test](#real-adf-batch) · [All sizes](#finding-all-sizes) · [Scan area](#scan-area-and-output-size) · [Resize results](#latest-verification) · [Approved boards](#6a-where-the-approved-design-screenshots-are) · [Reproduction](#checks-on-the-rebuilt-app) · [Earlier discussion](#7-discussion-and-decisions)

## Page state and receipt straightening

The reported problems were a disappearing measurement, a tilted receipt with Straighten enabled, duplicate size selectors and controls that disagreed across pages. This section describes the 13 December build. Earlier screenshots below preserve the design history.

| Identify | Crop and rotate | Custom output |
|---|---|---|
| [![Input type only](page-state/identify.png)](page-state/identify.png) | [![Sheet controls](page-state/crop.png)](page-state/crop.png) | [![Manual size in mm](page-state/custom.png)](page-state/custom.png) |

**Identify** describes the item. Unspecified leaves its type open. Type suggestions respect switches and filters you changed manually. Clear type removes the type suggestions. Restore type defaults clears those manual overrides while keeping the chosen sheet, tone and hand edits.

**Crop and rotate → Output size** is the only sheet selector. A4, A5 and No frame are immediately available. Presets opens 26 formats. Another chosen format occupies the middle shortcut, with the full name and measurements below. Custom accepts 10–600 mm per side with a decimal point or comma, up to 100 megapixels at the page resolution. Apply commits the draft. Cancel and Escape leave the page alone. A sheet that cannot hold the content keeps the processed image size and shows a warning. A final hand crop can also change export dimensions.

### One set of edits for each page

The [page](../../../shinscan/app/src/doc.rs) holds the original, edit settings and last completed preview. [Page state](../../../shinscan/app/src/page_state.rs) binds pending controls to the page ID and commits before page switches, copying, changing type, export and asynchronous scanner events. Each copy has its own ID and points to the same untouched capture. Older render results cannot replace a newer revision. Changing a setting while comparing the original returns to the edited preview.

The [state replay](../../../shinscan/tools/ui-page-state.ps1) checks the selected page, settings and accessible controls across all five workspaces. It duplicates one capture, changes only the second page, visits both repeatedly, opens Custom and cancels. See the [synthetic steps](page-state/steps.json) and [example JSON Lines trace](page-state/pages.jsonl). Each record includes capture and page IDs, the active tab, settings, manual overrides, region, rotation, hand crop, marks, redactions, tone and processing status. Output dimensions refer to the last completed render. The trace is an opt-in diagnostic for development builds with tooling enabled. It omits filenames and pixels and does not restore sessions. Normal scans create no state log.

The synthetic chart exercises the size fallback. A second run on the saved receipt verified actual A4 output at 2480 × 3508 px with Straighten off and A5 at 1748 × 2480 px with Straighten on. Both copies kept the same capture ID. Only synthetic screenshots and logs are included here.

### Straightening small receipts

The scanner frame was level. The grayscale receipt’s ink was tilted by 2.34°. The old detector discarded the local angle when most of the top edge disappeared against the white lid. [The detector](../../../shinscan/crates/shinscan-image/src/profile.rs) now measures the ink independently. It can recover a faint roll edge from separated fragments repeated on adjacent lines, with a matching strong opposite edge and a plausible roll width. A missing edge alone cannot establish the roll length. A blank image gives zero rotation.

| Saved scan at 300 dpi | Corrected tilt | Outline in pixels | Residual on A4 |
|---|---:|---:|---:|
| Grayscale | 2.34° | 664 × 1377 | 0.00° |
| Color | 2.32° | 669 × 1376 | 0.00° |

The [image regression](../../../shinscan/app/src/jobs.rs) compares automatic processing using Upright, Crop and Straighten with the Receipt type. It also checks the receipt pixels row by row after centering on A4. The estimate changed from 55.8 × 105.6 to 56.2 × 116.6 mm when the faint outline became measurable. Its row stayed visible at full opacity during three toggles. The Straighten switch stayed at y = 506.47 in all 12 samples at 1100 × 720. These are image estimates, not physical measurements of the paper.

### Reproduction on Windows

Run from the shinscan directory. The state replay creates a fresh temporary directory. For a private 300 dpi receipt add `-Receipt <image-path>` to the state replay. Set `SHINSCAN_RECEIPT` to that file before the Rust tests to include the optional real-image check. Keep these private UI trees outside the repository.

```powershell
cargo build --release -j 6
cargo test --release -j 6 -p shinscan -p shinscan-image -- --test-threads=3
pwsh -File tools/ui-page-state.ps1
pwsh -File tools/ui-test.ps1 -Size 1100x720 -Out "$env:TEMP/ShinScan-dark"
pwsh -File tools/ui-test.ps1 -Size 1100x720 -TextSize 1.3 -Theme light -Out "$env:TEMP/ShinScan-light"
pwsh -File tools/ui-resize-test.ps1
```

Verification covered 87 Rust tests, 192 UI checks per theme and 112 resize samples, including the minimum window and both page strip positions. No new scan or feeder pass was needed.

## Motion across controls

[Watch the 60 fps replay](motion/controls/controls.mp4) · [Input sequence](../../../shinscan/tools/controls.json) · [Final UI tree](motion/controls/controls.tree.json)

The top labels felt smoother than the rest of the app. Rune’s full-width selector painted the active option separately in each cell. ShinScan now uses Rune’s keyboard-accessible radio group with one shared highlight. Each label and pointer target stays in its own grid cell. The shorter spring timings on smaller controls keep repeated clicks responsive. This uses the existing Rune fork unchanged.

| In the replay | What to look for |
|---|---|
| 0–1.6 s | The source highlight slides to Film and back. This synthetic scanner offers Film. The same selector handles Flatbed and ADF on scanners with both. |
| 1.6–4.7 s | A4, A5 and No frame keep fixed label positions. Crop to page edges moves its thumb inside the track in both directions. The optional centering row comes after Straighten so it can disappear without shifting the other switches. |
| 4.7–7.4 s | The underline follows the chosen category. New cards fade in from four points below while the old grid leaves immediately. Document types and output sizes share this behavior. |
| 7.4–10.7 s | Selecting Heal moves the tool rail highlight. The same surface follows the chosen cleanup tool across rows and columns. Undo, Clear all and Done remain one row when Radius disappears. |

The new [settings controls](../../../shinscan/crates/shinscan-settings/src/lib.rs) also cover item count, color mode, bit depth, page strip position, text size, filter strength and curve channel. [Buttons and tools](../../../shinscan/app/src/ui.rs) share faster press feedback and a softer release. [Page thumbnails](../../../shinscan/app/src/panels.rs) keep a constant border width. The dragged tile follows the pointer directly as the other tiles slide aside. The image canvas, crop handles, brush strokes and slider drags stay direct.

[UI tests](../../../shinscan/tools/ui-test.ps1) measure intermediate positions and final alignment, compare label bounds, and repeat with reduced motion enabled. They also check for outgoing text during [cleanup tool changes](../../../shinscan/app/src/brush.rs). The release build passed 81 Rust tests and [112 resize samples](../../../shinscan/tools/ui-resize-test.ps1). The demo uses the built-in test page at 1100 × 720. No hardware was used for these motion checks.

## Scan first, identify afterward

**Scan → Identify → adjust if needed → Export.** The first preview shows the capture with no automatic page edits or paper frame. This replaces the earlier input selector. A user can scan once, then try different interpretations of the same pixels. The scanner source, capture area, resolution, color mode and bit depth still determine what data is available. For example, capturing in Color keeps the option of restoring colored ink after trying a grayscale receipt.

- **Scan** keeps device settings and capture presets. ADF paper length is independent of the output sheet. Skipping blank feeder pages is opt-in. Files opened from disk also go to **Identify**.
- **One item** opens with **Unspecified**. Click the type card or **All types**. Choosing a type rebuilds the preview from the saved pixels and preserves manual changes. **Clear type** keeps the selected output sheet. **Restore type defaults** resets manual switches and filters. Undo manual marks before changing type so they cannot shift onto different content.
- **Several** finds separate items in a flatbed image. You can set a common type first. Click a numbered marker or the matching row to override that item. Review the outlines and count, then choose **Split into N pages** to see each adjusted preview. The pages use separate settings and share the full capture in memory. Keeping originals on disk is a separate preference. Start before manual cropping, rotation, marks or tone edits. Leave space between objects. There is no freehand box editor for missed or overlapping items.
- **Crop and rotate → Output size** sets the exported sheet independently of the type. **No frame** preserves the processed dimensions. **A4** centers a small item at actual size. **Presets** opens the gallery. **Custom** accepts dimensions in millimeters.

| Group | Choices and effects |
|---|---|
| Paper | Document cleans paper in color. Text page sharpens in grayscale. Faded copy strengthens cleanup. Handwriting keeps color and uses gentle cleanup. Invoice accepts 14 × 21 cm, A5, A4, Letter or editable 30–600 mm dimensions with decimal commas or points. |
| Receipts | Receipt checks both roll widths. Payment slip means a narrow 57–58 mm card terminal receipt. Shop receipt means an 80 mm checkout roll. All three deepen thermal ink and use grayscale output. Turn off **Grayscale output** under Clean up to retain captured color. |
| Cards | ID or bank card and Business card use different expected dimensions to guide edge detection on the glass. |
| Photos | Photo print reduces grain. Postcard checks for a 10 × 15 cm print. Magazine removes printing dots. |

### Identify screenshots and checks

These are the earlier 12 December captures. The [13 December screens](#page-state-and-receipt-straightening) show the current location of the size controls.

![Numbered card and photo on the same capture](identify/pair.png)

| View | Files |
|---|---|
| Scan with device controls only | [Screenshot](identify/scan.png) · [Tree](identify/scan.tree.json) · [Script](identify/scan.json) |
| Identify on an untouched page | [Screenshot](identify/page.png) · [Tree](identify/page.tree.json) · [Script](identify/page.json) |
| All 14 choices at 1440 × 900 | [Screenshot](identify/gallery.png) · [Tree](identify/gallery.tree.json) · [Script](identify/gallery.json) |
| Invoice dimensions | [Screenshot](identify/invoice.png) · [Tree](identify/invoice.tree.json) · [Script](identify/invoice.json) |
| Receipts by roll width | [Screenshot](identify/rolls.png) · [Tree](identify/rolls.tree.json) · [Script](identify/rolls.json) |
| Gallery at 720 × 500 with 130% text, light theme | [Screenshot](identify/small.png) · [Tree](identify/small.tree.json) · [Script](identify/small.json) |
| Two detected items with different types | [Screenshot](identify/pair.png) · [Tree](identify/pair.tree.json) · [Script](identify/pair.json) |
| Second page after splitting | [Screenshot](identify/split.png) · [Tree](identify/split.tree.json) · [Script](identify/split.json) |

The [synthetic pair](identify/sample-pair.png) supplies the last two runs. Use its full path as `SHINSCAN_DEMO` with `--realtime`. The remaining examples use `SHINSCAN_DEMO=glass`. Standard views are 1100 × 720 in dark mode unless labeled otherwise. The receipt replay and its UI trees remain private.

The saved 300 dpi receipt opened at 2550 × 3507 pixels. Payment slip corrected about 2.3° of tilt and returned 669 × 1376 pixels (56.6 × 116.5 mm). A4 produced 2480 × 3508 pixels. The regression test checked equal grayscale channels and every row of the centered receipt against the unframed image. This run reused the original scan and did not feed new paper.

The release build passed 81 app and image tests. Tests cover unadjusted capture, per-page settings, canceling an invoice draft, independent edits after splitting and retention of the shared original. [UI tests](../../../shinscan/tools/ui-test.ps1) passed 162 checks at each of 1100 × 720 and 1440 × 900. The [resize test](../../../shinscan/tools/ui-resize-test.ps1) covered 112 samples with Pages on the bottom and left across all five workspaces. See the [type gallery and processing settings](../../../shinscan/app/src/identify.rs) and [item review and splitting](../../../shinscan/app/src/multi.rs).

## Input type and output size

*Earlier iteration. The Identify workspace above replaces these capture presets.*

**Scan → Input type** sets the defaults for a new scan. **Output size → All sizes** sets its sheet. Use **No frame** for the measured item alone, or **A4** for a centered copy at actual size. The scanner still reads the flatbed or the area selected in Preview. In **Crop and rotate**, change the input type and output sheet for the displayed page. Export uses the resulting dimensions. Print at 100% to keep them.

| Flatbed input | What guides detection | Starting settings when available |
|---|---|---|
| Receipt | A narrow or wide roll, variable length | 300 dpi, Gray, straighten, crop, clean paper, darker thermal ink and dust removal |
| ID or bank card | ID-1, either orientation, allowance for rounded corners | 300 dpi, Color, straighten and crop. Keeps photos and colored artwork |
| Invoice · 14 × 21 cm | The requested 140 × 210 mm form, distinct from A5 | 300 dpi, Color, straighten, crop, turn upright and clean paper |

These three presets start with one item on the flatbed and no output frame. Document still starts with A4. Change Gray to Color before scanning if ink color matters. The 26 fixed sheets now include the invoice. The [ID-1 dimensions](https://www.iso.org/obp/ui?_escaped_fragment_=iso%3Astd%3Aiso-iec%3A7810%3Aed-3%3Av1%3Aen) and [Epson roll specifications](https://download4.epson.biz/sec_pubs/bs/pdf/TM-P80IIAC_trg_en_revF.pdf#page=98) guide the [outline detector](../../../shinscan/crates/shinscan-image/src/profile.rs). Receipt widths near 57.5 and 79.5 mm are accepted as measured. The fixed formats use nominal dimensions only when the image supports them. The 14 × 21 cm preset applies to that particular form.

The four workspace tabs use the same text treatment. Scan opens its settings. **Ctrl+Enter** starts a scan from any workspace. The scanner icon remains on the Scan page action. The 1100 × 720 captures below use the synthetic scanner. The test chart is the previously opened page and stays unchanged when the next input changes.

| Input types | Receipt at item size | Receipt on A4 | Edit the selected page |
|---|---|---|---|
| [![Choose input](profiles/types.png)](profiles/types.png) [Tree](profiles/types.tree.json) · [Script](profiles/types.json) | [![Gray receipt](profiles/receipt.png)](profiles/receipt.png) [Tree](profiles/receipt.tree.json) · [Script](profiles/receipt.json) | [![A4 output](profiles/framed.png)](profiles/framed.png) [Tree](profiles/framed.tree.json) · [Script](profiles/framed.json) | [![Edit page](profiles/edit.png)](profiles/edit.png) [Tree](profiles/edit.tree.json) · [Script](profiles/edit.json) |

### Real receipt on a white lid

One 300 dpi color scan of the HP flatbed produced a 2550 × 3507 px image. The original detector reported 56.3 × 105.2 mm. It used the fallback above the printing and lost roughly 11 mm of blank paper. The top edge includes highlights just one level brighter than the lid. Looking for a shadow alone missed them.

- Independent measurement gave about 56.4 × 116.5 mm, with a tilt of −2.37°. Both delivered PDFs use this crop. The receipt is centered on A4 with margins of about 76.8 mm horizontally and 90.2 mm vertically. The background marks in the blank margins were cleaned separately.
- The new detector measured −2.32° and 669 × 1376 px, about 56.6 × 116.5 mm. It estimated tilt from the printed region, located the top and bottom before cleanup, and inferred the sides from their endpoints. These are estimates. If a pair cannot be confirmed, the app falls back to automatic cropping and reports uncertainty.
- The user found the text lighter than the hand-edited copy. Among pixels below 210 on an 8-bit scale, the share below 10 rose from 16% to 42%, compared with 40% in the reference image. Normal receipt cleanup deepens thermal print. Gentle skips that extra step. Card cleanup starts disabled.
- The compact PDF uses a single grayscale channel and binary Flate compression. The A4 copy went from 206,156 bytes for the darker RGB reference export to 93,441 bytes. Both page sizes rendered identically to the corresponding darker copies at 300 dpi. [ShinScan's PNG and PDF writers](../../../shinscan/crates/shinscan-image/src/io.rs) now store equal RGB samples once. The check is per page and preserves color when any output pixel has unequal channels.
- The private originals, comparison PDF and personal exports stay outside this repository. Only the receipt was tested on paper. The card and invoice tests used synthetic outlines. A new physical capture using the Gray preset remains untested.

### Verification for input types

79 release tests passed across the app and image crate. Set `SHINSCAN_RECEIPT` to a local 300 dpi flatbed PNG before running `cargo test --release -j 6 -p shinscan -p shinscan-image` in `shinscan/` to include the real placement check. It compares all processed pixels with the centered region of the A4 result. [Workspace tests](../../../shinscan/tools/ui-test.ps1) passed 139 checks each at 1100 × 720 and 1440 × 900. The [resize test](../../../shinscan/tools/ui-resize-test.ps1) caught a clipped selector with 130% text at 500 px height. Reusing the section heading for Input type cleared all 112 samples.

## Feeder test and scan presets

### Real ADF batch

On 12 December the user requested one real run with the loaded HP OfficeJet 5200 series. The Document preset scanned six sheets in color at 300 dpi through the single-sided ADF. The app saved six lossless PNGs and a six-page A4 PDF in a separate local folder under Pictures/ShinScan. The originals, PDF and any trees from the physical batch remain outside the repository. The feeder needs a manual reload for another batch.

- All six original PNGs passed file integrity checks. Each measured 2550 × 3649 pixels, including the scanner margin.
- All six PDF pages rendered successfully. The embedded images were 2480 × 3508 pixels or the rotated equivalent. Page 3 has little ink but contains marks, so the blank-page filter kept it. ShinScan reported turning page 4 by 180° and page 5 by 90°. Page 5 is landscape. The checks verified page counts, dimensions, rendering and ink coverage. They did not establish the intended reading direction of every page.
- The physical batch ran before the following interface changes. Verification of the new controls used the HP for discovery and a synthetic page for editing, without another feed.

### Finding all sizes

**Scan → Output size → All sizes** sets the next scan. The current size and button stay just above Scan page or Scan pages when the settings scroll. **Crop and rotate → Output size → All sizes** changes the displayed page. When no page is open the choice applies to the next scan. The [gallery](../../../shinscan/app/src/panels.rs) identifies its target and resolution. A4 is the Document default. No frame follows the cropped image dimensions.

| Category | Formats |
|---|---|
| Paper | A3, A4, A5, A6, Invoice 14 × 21 cm, Letter, Legal, B5 ISO, B5 JIS, B4 JIS, Executive, Half letter, Folio, Tabloid |
| Photos | 10 × 15 cm, 13 × 18 cm, 3.5 × 5 in, 4 × 6 in, 5 × 7 in, 8 × 10 in |
| Cards | ID or bank card, Business card, Postcard (JP) |
| Envelopes | DL, C5, #10 |

| Scan · next output | Crop and rotate · selected page | All 25 sizes |
|---|---|---|
| [![All sizes in Scan](presets/document.png)](presets/document.png) [Tree](presets/document.tree.json) · [Input](presets/document.json) | [![All sizes in Crop and rotate](presets/page.png)](presets/page.png) [Tree](presets/page.tree.json) · [Input](presets/page.json) | [![Next scan gallery](presets/all.png)](presets/all.png) [Tree](presets/all.tree.json) · [Input](presets/all.json) |

### Scanner refresh and presets

The [refresh control](../../../shinscan/app/src/ui.rs) uses two circular arrows. A refresh keeps the scanner selected by identity even if the device order changes. The test recorded the HP [before refresh](presets/presets.tree.0.json), [during discovery](presets/presets.tree.1.json) and [after refresh](presets/presets.tree.2.json).

**Document**, **No adjustments** and **Photo** were the built-in choices on the HP before the three flatbed presets above. No adjustments disables automatic crop, rotation, cleanup, framing and filters. It leaves the capture area alone. **Film** requires a scanner with a film or transparency source, which the synthetic scanner supports. Saving settings is separate from selecting a [preset](../../../shinscan/app/src/purposes.rs). Use **Save as preset…** at the bottom of the scrolling scan settings for a recurring job. A preset stores the next scan settings, even when another page is open. It excludes the destination and file name.

| HP after refresh | Save scan preset | Small window | Small gallery |
|---|---|---|---|
| [![HP and supported presets](presets/presets.png)](presets/presets.png) [Tree](presets/presets.tree.json) · [Input](presets/presets.json) | [![Save dialog](presets/save.png)](presets/save.png) [Tree](presets/save.tree.json) · [Input](presets/save.json) | [![All sizes remains visible at minimum height](presets/min.png)](presets/min.png) [Tree](presets/min.tree.json) · [Input](presets/min.json) | [![Two-column format gallery](presets/narrow.png)](presets/narrow.png) [Tree](presets/narrow.tree.json) · [Input](presets/narrow.json) |

### Verification for the preset changes

77 release unit tests passed. The [UI tests](../../../shinscan/tools/ui-test.ps1) passed 134 checks per configuration, including selection of Letter for the next scan while the existing page stays A4. The [resize tests](../../../shinscan/tools/ui-resize-test.ps1) passed 112 samples and check the visible preset and size controls. See [commands](#latest-verification). The HP refresh replay uses live discovery with isolated preferences and automatic feeding disabled. All other captures in [this set](presets/) use the glass demo.

| Workspace | Dark · 1440 × 900 | Light · 1440 × 900 | Larger · 1100 × 720 |
|---|---|---|---|
| Scan | [![Scan · dark](presets/dark/1-scan.png)](presets/dark/1-scan.png) [Tree](presets/dark/1-scan.tree.json) | [![Scan · light](presets/light/1-scan.png)](presets/light/1-scan.png) [Tree](presets/light/1-scan.tree.json) | [![Scan · larger](presets/larger/1-scan.png)](presets/larger/1-scan.png) [Tree](presets/larger/1-scan.tree.json) |
| Crop and rotate | [![Crop and rotate · dark](presets/dark/2-crop-and-rotate.png)](presets/dark/2-crop-and-rotate.png) [Tree](presets/dark/2-crop-and-rotate.tree.json) | [![Crop and rotate · light](presets/light/2-crop-and-rotate.png)](presets/light/2-crop-and-rotate.png) [Tree](presets/light/2-crop-and-rotate.tree.json) | [![Crop and rotate · larger](presets/larger/2-crop-and-rotate.png)](presets/larger/2-crop-and-rotate.png) [Tree](presets/larger/2-crop-and-rotate.tree.json) |
| Clean up | [![Clean up · dark](presets/dark/3-clean-up.png)](presets/dark/3-clean-up.png) [Tree](presets/dark/3-clean-up.tree.json) | [![Clean up · light](presets/light/3-clean-up.png)](presets/light/3-clean-up.png) [Tree](presets/light/3-clean-up.tree.json) | [![Clean up · larger](presets/larger/3-clean-up.png)](presets/larger/3-clean-up.png) [Tree](presets/larger/3-clean-up.tree.json) |
| Light and color | [![Light and color · dark](presets/dark/4-light-and-color.png)](presets/dark/4-light-and-color.png) [Tree](presets/dark/4-light-and-color.tree.json) | [![Light and color · light](presets/light/4-light-and-color.png)](presets/light/4-light-and-color.png) [Tree](presets/light/4-light-and-color.tree.json) | [![Light and color · larger](presets/larger/4-light-and-color.png)](presets/larger/4-light-and-color.png) [Tree](presets/larger/4-light-and-color.tree.json) |

## One moving workspace highlight

[Watch the 4.8 second capture from the native app](motion/flow.mp4) · [Input sequence](motion/flow.json) · [Final tree](motion/flow.tree.json)

The user described a bubble in a spirit level. One continuous track now holds Scan, Crop and rotate, Clean up and Light and color. The [header](../../../shinscan/app/src/ui.rs) uses Rune’s existing grid and motion support. A single blue highlight sits behind the selected tab. Its leading and trailing edges have slightly different spring timings so it stretches as it moves between labels of different widths. Clicking again while it travels redirects the same highlight. Reduced motion places it immediately. Hover brightens the text and icon. Export sits outside the track with a smaller corner radius. All four labels and their click targets keep their positions.

Rune’s default fade also left outgoing settings visible under the incoming ones. The [panel](../../../shinscan/app/src/panels.rs) clears the old settings immediately and gives the new settings a 150 ms fade. The selected heading and keyboard focus respond immediately.

The video was recorded at 1100 × 720, Larger text and 60 fps with the synthetic glass page. All 95 sampled trees showed a single indicator and identical tab, text and Export bounds. Samples show the [starting position](motion/flow.tree.0.json), [travel between tabs](motion/flow.tree.24.json), [a rapid switch](motion/flow.tree.64.json) and [the final position](motion/flow.tree.94.json). To repeat, use the [replay setup](#replay-an-interaction) with `motion/flow.json` and `--video flow.mp4 --fps 60 --frames 288`.

### ADF status without a flash

The first sensor query used to show “Automatic document feeder. Check that the pages are loaded.” until the scanner answered. That could sound like a warning even with a full feeder. The [sensor state](../../../shinscan/app/src/main.rs) now distinguishes a pending request, an unavailable reading, an empty feeder and a loaded feeder. The right end of the **Full sheet** line stays empty while waiting, then shows **Check paper**, **Load paper** or **Paper loaded**. The row height stays fixed. Switching back to Flatbed immediately removes the ADF status. Re-clicking the selected source preserves the current settings. The [worker](../../../shinscan/app/src/jobs.rs) tags readings so late replies from a previous selection cannot overwrite the current one.

I tested the HP OfficeJet 5200 series with isolated preferences and automatic feeding disabled. I selected ADF twice, returned to Flatbed, and selected ADF again. The physical sensor reported loaded both times. The feeder stayed untouched. Across 86 samples, the status line stayed at the same height and vertical position, with no overlapping outgoing labels. The initial switch went from [Flatbed](motion/source.tree.0.json) to [waiting for the sensor](motion/source.tree.4.json) to [paper loaded](motion/source.tree.12.json). The [repeat click](motion/source.tree.24.json) kept the reading visible. These inputs are specific to the source ordering of this device.

[![Final ADF panel with a single line for area and paper status](motion/source.png)](motion/source.png) [Tree](motion/source.tree.json) · [Input](motion/source.json)

<details>
<summary>Intermediate captures during diagnosis</summary>

| Initial demo | Initial discovery before hardware replied | First ADF check | Return to ADF |
|---|---|---|---|
| [![First moving highlight build](motion/crop.png)](motion/crop.png) [Tree](motion/crop.tree.json) · [Input](motion/crop.json) | [![Discovery running on the accelerated clock](motion/flatbed.png)](motion/flatbed.png) [Tree](motion/flatbed.tree.json) · [Input](motion/flatbed.json) | [![First real sensor result](motion/adf.png)](motion/adf.png) [Tree](motion/adf.tree.json) · [Input](motion/adf.json) | [![Sensor round trip](motion/sensor.png)](motion/sensor.png) [Tree](motion/sensor.tree.json) · [Input](motion/sensor.json) |

</details>

### Tests for the moving selection

76 Rust unit tests passed. The [workspace tests](../../../shinscan/tools/ui-test.ps1) passed 128 checks in each configuration below, including rapid reversals, reduced motion, moving and settled geometry, and clearing outgoing labels. The [resize tests](../../../shinscan/tools/ui-resize-test.ps1) passed 112 sampled frames. [Run both suites](#latest-verification). The screenshots below replace the previous header studies for this build.

| Workspace | Dark · 1440 × 900 | Light · 1440 × 900 | Larger · 1100 × 720 |
|---|---|---|---|
| Scan | [![Scan · dark](motion/dark/1-scan.png)](motion/dark/1-scan.png) [Tree](motion/dark/1-scan.tree.json) | [![Scan · light](motion/light/1-scan.png)](motion/light/1-scan.png) [Tree](motion/light/1-scan.tree.json) | [![Scan · larger](motion/larger/1-scan.png)](motion/larger/1-scan.png) [Tree](motion/larger/1-scan.tree.json) |
| Crop and rotate | [![Crop and rotate · dark](motion/dark/2-crop-and-rotate.png)](motion/dark/2-crop-and-rotate.png) [Tree](motion/dark/2-crop-and-rotate.tree.json) | [![Crop and rotate · light](motion/light/2-crop-and-rotate.png)](motion/light/2-crop-and-rotate.png) [Tree](motion/light/2-crop-and-rotate.tree.json) | [![Crop and rotate · larger](motion/larger/2-crop-and-rotate.png)](motion/larger/2-crop-and-rotate.png) [Tree](motion/larger/2-crop-and-rotate.tree.json) |
| Clean up | [![Clean up · dark](motion/dark/3-clean-up.png)](motion/dark/3-clean-up.png) [Tree](motion/dark/3-clean-up.tree.json) | [![Clean up · light](motion/light/3-clean-up.png)](motion/light/3-clean-up.png) [Tree](motion/light/3-clean-up.tree.json) | [![Clean up · larger](motion/larger/3-clean-up.png)](motion/larger/3-clean-up.png) [Tree](motion/larger/3-clean-up.tree.json) |
| Light and color | [![Light and color · dark](motion/dark/4-light-and-color.png)](motion/dark/4-light-and-color.png) [Tree](motion/dark/4-light-and-color.tree.json) | [![Light and color · light](motion/light/4-light-and-color.png)](motion/light/4-light-and-color.png) [Tree](motion/light/4-light-and-color.tree.json) | [![Light and color · larger](motion/larger/4-light-and-color.png)](motion/larger/4-light-and-color.png) [Tree](motion/larger/4-light-and-color.tree.json) |

## Scan area and output size

A small receipt on a large flatbed illustrates the naming problem. Selecting the entire glass can capture a lot of empty background. Calling that “Original” suggests the scanner knows where the receipt ends. The user asked for separate concepts. The earlier label trial is retained [below](#scan-area-and-original-size).

| Where | Meaning |
|---|---|
| Scan → source | **Flatbed**, **ADF** or **ADF (2-sided)**, depending on the scanner. Film appears on devices that support it. |
| Scan → area under the source | **Full flatbed** shows the maximum area reported by the scanner. **Selected area** shows a rectangle drawn on the preview. The ADF says **Full sheet** and film uses **Film holder**. |
| Scan → scan type | **Document**, **Unprocessed**, **Photo** and **Film** are presets. Unprocessed turns off automatic cropping, framing, paper cleanup and extra filters. Choosing A4 or removing the output frame leaves the requested flatbed area alone. |
| Crop and rotate → Input image | The dimensions of the complete capture or opened file, including its background. Millimetres here come from pixel count and dpi, so rounding can differ from the scanner’s nominal dimensions. |
| Estimated content | Approximate bounds used by the placement algorithm, which can include a margin. Shown only when the algorithm reports bounds. Blank scans and fixed sheet windows produce no estimate. Exact physical paper size remains unknown. |
| Crop and rotate → Output size | **A4** is the Document default. **A5** is the second shortcut. **No frame** follows the cropped image dimensions. **Sizes** opens the gallery. If framing fails, the panel explains why the image retained its size. |

In the example, the input is 216.1 × 297.0 mm at 150 dpi. Its estimated content is 213.7 × 278.4 mm. Choosing A3 creates a 297 × 420 mm output sheet. The Scan panel separately shows the settings for the next scan.

| Full flatbed · next scan | Input, estimated content and A3 output | No frame |
|---|---|---|
| [![Full flatbed capture](responsive/capture.png)](responsive/capture.png) [Tree](responsive/capture.tree.json) · [Replay](responsive/capture.json) | [![Separate measurements on A3](responsive/estimate.png)](responsive/estimate.png) [Tree](responsive/estimate.tree.json) · [Replay](responsive/estimate.json) | [![No frame selected](responsive/none.png)](responsive/none.png) [Tree](responsive/none.tree.json) · [Replay](responsive/none.json) |

### Choosing an output size

The six Photoshop screenshots were references for grouping, scale drawings, dimensions and a visible selection. The scanner gallery has 25 fixed sizes. **All**, **Paper**, **Photos**, **Cards** and **Envelopes** stay above the scrolling cards. Letter is under Paper. Pick a card to apply it or press Escape to cancel. Screen, video, artboard and device presets have no scanner use here.

| All · 1440 × 900 | Photos · 800 × 550 · Larger |
|---|---|
| [![All size groups](responsive/gallery.png)](responsive/gallery.png) [Tree](responsive/gallery.tree.json) · [Replay](responsive/gallery.json) | [![Filtered photo formats](responsive/photos.png)](responsive/photos.png) [Tree](responsive/photos.tree.json) · [Replay](responsive/photos.json) |

### Responsive layout

At 900 × 600 with Larger text and saved widths of 310 and 555, the two side panels consumed the entire preview. At 800 × 540 the tool rail ran into Pages and the thumbnail was clipped. The [layout](../../../shinscan/app/src/ui.rs) now budgets space for the canvas before allocating panel widths. A left strip temporarily moves below the image when space runs out. Restoring the window restores the saved placement and widths.

| Before · 900 × 600 | After · same window and preferences |
|---|---|
| [![Lost preview with two saved wide panels](responsive/before-widepanels.png)](responsive/before-widepanels.png) [Tree](responsive/before-widepanels.tree.json) · [Replay](responsive/before-widepanels.json) | [![Preview restored with Pages along the bottom](responsive/left.png)](responsive/left.png) [Tree](responsive/left.tree.json) · [Replay](responsive/left.json) |

| Earlier clipping · 800 × 540 | Current minimum · 720 × 500 | Short and wide · 1320 × 500 |
|---|---|---|
| [![Earlier clipped tools and thumbnail](responsive/before-small.png)](responsive/before-small.png) [Tree](responsive/before-small.tree.json) · [Replay](responsive/before-small.json) | [![All tools and first thumbnail fit](responsive/small.png)](responsive/small.png) [Tree](responsive/small.tree.json) · [Replay](responsive/small.json) | [![Left thumbnail fitted vertically](responsive/short-left.png)](responsive/short-left.png) [Tree](responsive/short-left.tree.json) · [Replay](responsive/short-left.json) |

- The native minimum is 720 × 500 logical units. App text sizes remain available. Combined system and app text scaling is capped at the smaller of window width divided by 470 and height divided by 330 when necessary. Smaller windows shorten tab labels while preserving their full accessible names.
- The [Pages strip](../../../shinscan/app/src/panels.rs) uses two rows of actions at narrow widths. Vertical thumbnails fit the available height. Reordering uses the visible orientation and thumbnail dimensions. Compact toolbars keep controls reachable and Settings scrolls. Fit updates the zoom percentage after the canvas is measured.
- Additional diagnostic captures are below. The first 900 × 600 comparison used default bottom placement, before the saved Left preference was loaded correctly. The resize replay started at 1440 × 900. Its intermediate trees show [start](responsive/before-resize.tree.0.json), [transition](responsive/before-resize.tree.1.json) and [end](responsive/before-resize.tree.2.json).

| Earlier bottom layout | Earlier resize to 880 × 600 | Scrollable settings at minimum size |
|---|---|---|
| [![Default placement in the earlier build](responsive/before-left.png)](responsive/before-left.png) [Tree](responsive/before-left.tree.json) · [Replay](responsive/before-left.json) | [![Earlier resize](responsive/before-resize.png)](responsive/before-resize.png) [Tree](responsive/before-resize.tree.json) · [Replay](responsive/before-resize.json) | [![Small window settings](responsive/settings.png)](responsive/settings.png) [Tree](responsive/settings.tree.json) · [Replay](responsive/settings.json) |

### Workspace selection studies

These earlier studies compared solid blue, tint and underline in the same fixed bounds. The user found adjacent pills distracting and suggested a single sliding highlight. The [moving selection](#one-moving-workspace-highlight) supersedes these studies and removes the experimental environment switch.

| Solid · default | Tint and outline | Underline |
|---|---|---|
| [![Solid blue selection](responsive/solid.png)](responsive/solid.png) [Tree](responsive/solid.tree.json) · [Replay](responsive/solid.json) | [![Blue outline and tint](responsive/tint.png)](responsive/tint.png) [Tree](responsive/tint.tree.json) · [Replay](responsive/tint.json) | [![Blue underline](responsive/line.png)](responsive/line.png) [Tree](responsive/line.tree.json) · [Replay](responsive/line.json) |

### Latest verification

- 75 release unit tests passed, with 32 in the app, 24 in devices and 19 in image processing. Coverage includes flatbed selection, both ADF modes, content estimates and a width sweep in both directions from 720 through 1920 for each text size and several saved widths.
- The [workspace suite](../../../shinscan/tools/ui-test.ps1) passed **102 checks per configuration**. It checks tab and label positions during clicks, centered output choices, the unchanged flatbed area across presets, filtering the gallery to six photos, restoring all 25 sizes, reopening and Escape.
- The [resize test](../../../shinscan/tools/ui-resize-test.ps1) passed **112 sampled frames** across two runs with four workspace selections. The [replay](responsive/resize.json) moves through 1600 × 940, 720 × 500, 1320 × 500 and 770 × 950, then returns to 1600 × 940. The runs use bottom placement at Normal and Left at Larger with saved widths 460 and 560. They check header separation, preview space, tools, thumbnail containment, status controls and restoration of saved geometry. The first run with wide panels exposed the vertical thumbnail issue at 1083.84 × 500.
- [Tear](https://github.com/anomalyco/tear) was reviewed again and left uninstalled. Deterministic action sequences could test job ordering and undo later. Rune already replays clicks and window sizes and provides the rendered bounds these tests need. This pass used the built-in test scanner, isolated preferences and scale 1. No physical feed or new flatbed scan was needed. Hardware-specific and mixed-monitor scaling remain unverified.

Run from the repository root in PowerShell after the [release build](#checks-on-the-rebuilt-app). Use a new output directory to keep the archived images intact.

```powershell
$run = Join-Path $env:TEMP ("shinscan-" + [guid]::NewGuid())
pwsh -File shinscan/tools/ui-test.ps1 -Out "$run/dark"
pwsh -File shinscan/tools/ui-test.ps1 -Out "$run/light" -Theme light
pwsh -File shinscan/tools/ui-test.ps1 -Out "$run/larger" -Size 1100x720 -TextSize 1.3
pwsh -File shinscan/tools/ui-resize-test.ps1 -Out "$run/resize"
```

For individual [replays](#replay-an-interaction), use the built-in glass demo and 60 fps. Capture 0.45 seconds after the last pointer move. The input and A3 examples use Normal at 1440 × 900. The three selection studies and No frame use Larger at 1100 × 720. A background render may require extra frames on slower machines. See [the new captures](responsive/) for the PNGs, input sequences and trees.

| Workspace | Dark · 1440 × 900 | Light · 1440 × 900 | Larger · 1100 × 720 |
|---|---|---|---|
| Scan | [![Scan · dark](responsive/dark/1-scan.png)](responsive/dark/1-scan.png) [Tree](responsive/dark/1-scan.tree.json) | [![Scan · light](responsive/light/1-scan.png)](responsive/light/1-scan.png) [Tree](responsive/light/1-scan.tree.json) | [![Scan · larger](responsive/larger/1-scan.png)](responsive/larger/1-scan.png) [Tree](responsive/larger/1-scan.tree.json) |
| Crop and rotate | [![Crop and rotate · dark](responsive/dark/2-crop-and-rotate.png)](responsive/dark/2-crop-and-rotate.png) [Tree](responsive/dark/2-crop-and-rotate.tree.json) | [![Crop and rotate · light](responsive/light/2-crop-and-rotate.png)](responsive/light/2-crop-and-rotate.png) [Tree](responsive/light/2-crop-and-rotate.tree.json) | [![Crop and rotate · larger](responsive/larger/2-crop-and-rotate.png)](responsive/larger/2-crop-and-rotate.png) [Tree](responsive/larger/2-crop-and-rotate.tree.json) |
| Clean up | [![Clean up · dark](responsive/dark/3-clean-up.png)](responsive/dark/3-clean-up.png) [Tree](responsive/dark/3-clean-up.tree.json) | [![Clean up · light](responsive/light/3-clean-up.png)](responsive/light/3-clean-up.png) [Tree](responsive/light/3-clean-up.tree.json) | [![Clean up · larger](responsive/larger/3-clean-up.png)](responsive/larger/3-clean-up.png) [Tree](responsive/larger/3-clean-up.tree.json) |
| Light and color | [![Light and color · dark](responsive/dark/4-light-and-color.png)](responsive/dark/4-light-and-color.png) [Tree](responsive/dark/4-light-and-color.tree.json) | [![Light and color · light](responsive/light/4-light-and-color.png)](responsive/light/4-light-and-color.png) [Tree](responsive/light/4-light-and-color.tree.json) | [![Light and color · larger](responsive/larger/4-light-and-color.png)](responsive/larger/4-light-and-color.png) [Tree](responsive/larger/4-light-and-color.tree.json) |

## Scan area and original size

**Historical label trial.** The current build replaces “Original” with “No frame” and displays the scan area separately. The following captures and counts record the earlier iteration.

The user found “As scanned” unclear. The [scan type](../../../shinscan/app/src/purposes.rs) now describes the area that will be captured. **Full flatbed** uses the entire scanner glass, **Selected area** uses a region drawn on the flatbed preview, and **Full sheet** applies to both ADF modes. The full flatbed estimate includes the scanner’s physical dimensions in millimetres. Changing the name leaves the chosen source and preview area intact.

In Crop and rotate, **Original** replaces “As is”. It keeps the dimensions after cropping without fitting the image to a standard sheet. This also applies to opened images. A4 is still the Document default. The older captures below show the previous wording.

| Scan type menu | Full flatbed selected |
|---|---|
| [![Full flatbed in Scan settings](scan-labels/scan-types.png)](scan-labels/scan-types.png) [Tree](scan-labels/scan-types.tree.json) · [Replay](scan-labels/scan-types.json) | [![Full flatbed selected](scan-labels/flatbed.png)](scan-labels/flatbed.png) [Tree](scan-labels/flatbed.tree.json) · [Replay](scan-labels/flatbed.json) |

| Original · Larger | Original · Small, narrow panel |
|---|---|
| [![Original selected at Larger text size](scan-labels/original.png)](scan-labels/original.png) [Tree](scan-labels/original.tree.json) · [Replay](scan-labels/original.json) | [![Original selected at Small text size](scan-labels/original-small.png)](scan-labels/original-small.png) [Tree](scan-labels/original-small.tree.json) · [Replay](scan-labels/original-small.json) |

The [label checks](scan-labels/) use the built-in scanner at 1100 × 720, with Larger text in dark mode and Small text in light mode. The Small test sets the saved panel width to 270 points. Both show the full word “Original” without clipping. A unit test covers both ADF modes and the preview selection without feeding paper. The label update passed 73 Rust unit tests and 99 UI checks per configuration in dark, light and Larger.

## Manual cleanup and paper sizes

The user reported a thin dark line near the bottom of a scan and streaks at the left. A shadow, a slightly skewed page or part of the scanner background can remain when the automatic crop cannot confidently identify an edge. A screenshot alone cannot identify the cause. Check the original with the comparison control before changing the scan. Manual cleanup keeps the page dimensions and the original scan.

### Removing a border

On a scanned or opened document, go to **Clean up → Manual cleanup**. The brush icon on the canvas also opens this section. The controls stay beside the page so they do not cover the edges.

- **Rectangle** clears a straight strip to white. Drag from just above a dark bottom line to the lower edge. The box can extend beyond the page.
- **4 corners** clears a slanted strip or trapezoid. Click the corners in order around its perimeter. The fourth click fills the area. Crossing the corners cancels the shape. This tool erases a selection. It does not warp or straighten the page.
- **Eraser** paints white along the pointer path. **Heal** estimates the fill from nearby paper and works better for uneven backgrounds. Adjust the radius with the slider or the bracket keys. Film uses Heal only.
- **Undo** or Ctrl+Z removes the last corner or completed edit. **Clear all** removes the manual cleanup edits on that page. **Done** or Esc returns to moving the page. These are cosmetic edits. Use the separate redaction tool for sensitive content.

The [controls](../../../shinscan/app/src/brush.rs) store shapes as fractions of the page. The [image code](../../../shinscan/crates/shinscan-image/src/marks.rs) applies them before redaction on the rendered copy, including the thumbnail and the image used for export. The original remains intact. Finish framing the page before retouching it, since changing the paper size can move content relative to these coordinates.

| Straight bottom and slanted left strips | Eraser on the right | After Undo and Done |
|---|---|---|
| [![Two white edge selections](cleanup/edges.png)](cleanup/edges.png) [Tree](cleanup/edges.tree.json) · [Replay](cleanup/edges.json) | [![White stroke added on right](cleanup/eraser.png)](cleanup/eraser.png) [Tree](cleanup/eraser.tree.json) · [Replay](cleanup/eraser.json) | [![Right edge restored](cleanup/undo.png)](cleanup/undo.png) [Tree](cleanup/undo.tree.json) · [Replay](cleanup/undo.json) |

The built-in test chart makes the white edits visible. Sample pixels at (208, 170) and (320, 522) changed to white and stayed white. The right edge at (522, 192) changed from pink to white and returned to the original pink after Undo. The center sample stayed unchanged.

### A4 and the format gallery

The saved settings paired Document with “As scanned”, which overrode the built-in A4 choice. [Startup](../../../shinscan/app/src/prefs.rs) now uses A4 for Document. Pick another sheet for the current page or session, or save a named purpose to reuse it. Photo, Film and the full scan preset keep their own defaults. Imported PDFs keep their page frames.

The earlier **Crop and rotate** picker offered A4, A5 and Original. A5 replaces Letter in the shortcuts to keep the smaller metric sheet handy. **All sizes** opens a scrollable gallery of 25 fixed formats with proportional outlines and dimensions. Letter is under North American paper. Click a card to apply it or close with Escape to keep the current size. If the page engine cannot find an item to frame or the item is too large, the panel explains why the scan size was kept.

| Light · Normal | Dark · Larger |
|---|---|
| [![All 25 formats](cleanup/size-gallery.png)](cleanup/size-gallery.png) [Tree](cleanup/size-gallery.tree.json) · [Replay](cleanup/size-gallery.json) | [![Gallery at Larger text size](cleanup/gallery-large.png)](cleanup/gallery-large.png) [Tree](cleanup/gallery-large.tree.json) · [Replay](cleanup/gallery-large.json) |

### Active workspace and verification

All four active workspaces use the same solid blue and white text. Scan retains a translucent blue tint when inactive. The previous grey highlight was too faint. Font, padding and border width stay fixed during selection. The [spec](../header-d.md), [tokens](../header-d.tokens.json) and [HTML reference](../header-d.html) record this revision.

| Workspace | Dark · 1440 × 900 | Light · 1440 × 900 | Larger · 1100 × 720 |
|---|---|---|---|
| Scan | [![Scan in dark](cleanup/dark/1-scan.png)](cleanup/dark/1-scan.png) [Tree](cleanup/dark/1-scan.tree.json) | [![Scan in light](cleanup/light/1-scan.png)](cleanup/light/1-scan.png) [Tree](cleanup/light/1-scan.tree.json) | [![Scan in larger](cleanup/larger/1-scan.png)](cleanup/larger/1-scan.png) [Tree](cleanup/larger/1-scan.tree.json) |
| Crop and rotate | [![Crop and rotate in dark](cleanup/dark/2-crop-and-rotate.png)](cleanup/dark/2-crop-and-rotate.png) [Tree](cleanup/dark/2-crop-and-rotate.tree.json) | [![Crop and rotate in light](cleanup/light/2-crop-and-rotate.png)](cleanup/light/2-crop-and-rotate.png) [Tree](cleanup/light/2-crop-and-rotate.tree.json) | [![Crop and rotate in larger](cleanup/larger/2-crop-and-rotate.png)](cleanup/larger/2-crop-and-rotate.png) [Tree](cleanup/larger/2-crop-and-rotate.tree.json) |
| Clean up | [![Clean up in dark](cleanup/dark/3-clean-up.png)](cleanup/dark/3-clean-up.png) [Tree](cleanup/dark/3-clean-up.tree.json) | [![Clean up in light](cleanup/light/3-clean-up.png)](cleanup/light/3-clean-up.png) [Tree](cleanup/light/3-clean-up.tree.json) | [![Clean up in larger](cleanup/larger/3-clean-up.png)](cleanup/larger/3-clean-up.png) [Tree](cleanup/larger/3-clean-up.tree.json) |
| Light and color | [![Light and color in dark](cleanup/dark/4-light-and-color.png)](cleanup/dark/4-light-and-color.png) [Tree](cleanup/dark/4-light-and-color.tree.json) | [![Light and color in light](cleanup/light/4-light-and-color.png)](cleanup/light/4-light-and-color.png) [Tree](cleanup/light/4-light-and-color.tree.json) | [![Light and color in larger](cleanup/larger/4-light-and-color.png)](cleanup/larger/4-light-and-color.png) [Tree](cleanup/larger/4-light-and-color.tree.json) |

- 72 release unit tests passed across the app (29), device layer (24) and image crate (19). These cover Document preferences, format coverage, edge pixels, rotated shapes, cleanup on re-render and undo on a duplicate. Run `cargo test --offline --locked --release -j 6 -p shinscan -p shinscan-devices -p shinscan-image -p shinscan-settings --lib --bins -- --test-threads=2` inside `shinscan/`.
- The [UI test](../../../shinscan/tools/ui-test.ps1) passed 97 checks in each configuration above. It verifies fixed header geometry, one prominent selection, centered paper choices, gallery selection, reopening and Escape. Use the [commands below](#checks-on-the-rebuilt-app) to repeat the checks. The earlier results below describe the preceding build.
- Replay the [cleanup scripts](cleanup/) using the [interaction instructions](#replay-an-interaction) with `SHINSCAN_DEMO=glass`, 60 fps, 1100 × 720 and app text size 1.3. Capture edges at 3.70 s, eraser at 5.18 s and undo at 6.10 s. The light gallery uses Normal at 1440 × 900. Both gallery captures use 1.25 s. No physical scan was made during this pass.

## What changed after evaluation

### Moving tabs and the A4 highlight

The user reported that the labels and whole workspace bar moved on each click. Switching between two Rune button styles changed the width of the selected text. Centering the bar distributed that change across other tabs and Export. [The new header](../../../shinscan/app/src/ui.rs) uses one font, padding and stroke width for each tab throughout its states. Color shows selection. Left and Right move focus and selection together. Home, End, Enter and Space work on the focused tab.

The user also flagged the A4 label in the 1100 × 720 Larger view. The original picker drew a 77.5 px highlight under a 92.94 px button. The label was centered in the button, leaving it about 23 px to the right of the highlight’s center. [The picker](../../../shinscan/app/src/panels.rs) now lets the segmented control fill its parent so each button draws its own selection. Long custom paper names stay in the menu and size description.

| Earlier Larger build | Corrected Larger build |
|---|---|
| [![A4 shifted toward Letter](after/before-page-size.png)](after/before-page-size.png) [Tree](after/before-page-size.tree.json) | [![A4 centered in the second cell](after/larger/2-crop-and-rotate.png)](after/larger/2-crop-and-rotate.png) [Tree](after/larger/2-crop-and-rotate.tree.json) |

### Layout and controls

- **Pages** defaults to a horizontal strip below the canvas, as the user preferred. Settings → Pages position switches between Bottom and Left. Drag thumbnails to reorder them or use the arrow controls. The selection follows the page as it moves. The left panel is resizable. The [saved layout](../../../shinscan/app/src/prefs.rs) is applied before the first frame.
- **Status and appearance** follow the user’s [Haul reference](https://github.com/lordsilver/haul). The Scan tab always reads “Scan”. The footer shows status, progress and the reported percentage, with space for zoom and a System / Light / Dark menu. Cancel stays in the Scan page position. The live view reserves space for the editing toolbar.
- **Readability** retains the system text scale and Small, Normal, Large and Larger. Panel minimum widths grow with text. The new [vector logo](../../../shinscan/app/assets/shinscan.svg) uses the halves of an S and a horizontal scan line. The same source drives the header and window icon.
- **Component style** follows the requested [shadcn/ui buttons](https://ui.shadcn.com/docs/components/base/button) and [switches](https://ui.shadcn.com/docs/components/base/switch). The native controls use zinc neutrals, a translucent blue Scan pill, outlined fields, subtle dividers, and stronger panel headings. The [settings rows](../../../shinscan/crates/shinscan-settings/src/lib.rs) give a switch one keyboard and pointer target with a wrapping label and a right-aligned track. This pass required no edits to Rune. It does not establish pixel parity with every shadcn component.
- **Scanner and page state** now use Flatbed and ADF, with automatic document feeder spelled out in help. [Feeder behavior](../../../shinscan/app/src/main.rs) reads the selected source type. The [selected page](../../../shinscan/app/src/doc.rs) has its own adjustment controls, separate from the next scan defaults. Selecting Film leaves a paper page’s tools and resolution intact. Returning to a duplicate restores its cleanup strength, orientation, filters and page size.

### Updated screenshots

Each image opens at full size. The trees record control bounds, accessibility state and painted elements. All page images here are synthetic.

The two rows show Scan selected and then Crop and rotate selected. Compare the left edge of each label and the position of Export. Scan retains its blue tint in both states.

[![Header with Scan selected above and Crop and rotate selected below](after-stable/top-bar-scan-on-off.png)](after-stable/top-bar-scan-on-off.png)

| Workspace | Dark · 1440 × 900 | Light · 1440 × 900 | Larger · 1100 × 720 |
|---|---|---|---|
| Scan | [![Scan in dark](after/dark/1-scan.png)](after/dark/1-scan.png) [Tree](after/dark/1-scan.tree.json) | [![Scan in light](after/light/1-scan.png)](after/light/1-scan.png) [Tree](after/light/1-scan.tree.json) | [![Scan in larger](after/larger/1-scan.png)](after/larger/1-scan.png) [Tree](after/larger/1-scan.tree.json) |
| Crop and rotate | [![Crop and rotate in dark](after/dark/2-crop-and-rotate.png)](after/dark/2-crop-and-rotate.png) [Tree](after/dark/2-crop-and-rotate.tree.json) | [![Crop and rotate in light](after/light/2-crop-and-rotate.png)](after/light/2-crop-and-rotate.png) [Tree](after/light/2-crop-and-rotate.tree.json) | [![Crop and rotate in larger](after/larger/2-crop-and-rotate.png)](after/larger/2-crop-and-rotate.png) [Tree](after/larger/2-crop-and-rotate.tree.json) |
| Clean up | [![Clean up in dark](after/dark/3-clean-up.png)](after/dark/3-clean-up.png) [Tree](after/dark/3-clean-up.tree.json) | [![Clean up in light](after/light/3-clean-up.png)](after/light/3-clean-up.png) [Tree](after/light/3-clean-up.tree.json) | [![Clean up in larger](after/larger/3-clean-up.png)](after/larger/3-clean-up.png) [Tree](after/larger/3-clean-up.tree.json) |
| Light and color | [![Light and color in dark](after/dark/4-light-and-color.png)](after/dark/4-light-and-color.png) [Tree](after/dark/4-light-and-color.tree.json) | [![Light and color in light](after/light/4-light-and-color.png)](after/light/4-light-and-color.png) [Tree](after/light/4-light-and-color.tree.json) | [![Light and color in larger](after/larger/4-light-and-color.png)](after/larger/4-light-and-color.png) [Tree](after/larger/4-light-and-color.tree.json) |

| Left layout and Light restored after restart | Synthetic scan in progress |
|---|---|
| [![Light theme and left Pages panel](after/left.png)](after/left.png) [Tree](after/left.tree.json) | [![Live scan with stable header](after/live.png)](after/live.png) [Tree](after/live.tree.json) |

### Startup with the HP OfficeJet 5200

| Searching | Opening | Ready |
|---|---|---|
| [![Reserved scanner fields](after/search.png)](after/search.png) [Tree](after/search.tree.json) | [![HP selected and opening](after/opening.png)](after/opening.png) [Tree](after/opening.tree.json) | [![Flatbed and ADF available](after/ready.png)](after/ready.png) [Tree](after/ready.tree.json) |

The startup capture used 1100 × 720, Larger text and clean preferences. The canvas prompt, scanner heading, search button, settings heading, Scan page and Open files stayed in place. The selected HP no longer triggers “No scanner yet” while opening. The first ready sample in this run was at 2.25 s on the capture clock. Discovery still waits for the drivers. This change targets visual stability. Native startup speed and perceived responsiveness on other hardware remain unmeasured.

### Checks on the rebuilt app

| Check | Result |
|---|---|
| Rust release tests | 26 app tests and 24 device tests passed. The settings crate built successfully. |
| [Workspace test](../../../shinscan/tools/ui-test.ps1) | 85 checks passed per run in dark, light and Larger. The test checks selected paper highlights and text centering for As is, A4, Letter and Other. The earlier broken A4 capture fails the new check. |
| [Held clicks](after/press.json) | With motion enabled, 80 samples at 20 Hz covered Scan → Crop and rotate → Clean up → Light and color → Scan. The earlier Normal build had 29 distinct arrangements of the five labels. The corrected build had one at Normal and one at Larger, with no change in any button or label bounds during the sequence. |
| [Interaction replay](after/flow.json) | Right from Crop selected Clean up. On a duplicate, Strong stayed with page 2 and page 1 returned to Normal. Dragging page 2 ahead of page 1 worked. Selecting Film kept the paper page controls. |
| Privacy and hardware | At this stage the only hardware capture was the [300 dpi flatbed test](#first-real-flatbed-scan). The subsequent [ADF test](#real-adf-batch) is recorded above. The rebuilt app used live discovery and synthetic pages. The ADF stack was still unused at that stage. The full physical scan transition has not been repeated on this build. |

Run from the repository root in PowerShell 7. The test harness uses temporary preferences and the built-in scanner. It multiplies 32 base points by 1.15 and by the chosen app text size. The Normal target is 36.8 px.

```powershell
Push-Location shinscan
cargo build --offline --locked --release -j 6 -p shinscan
cargo test --offline --locked --release -j 6 -p shinscan -p shinscan-settings -p shinscan-devices -- --test-threads=2
Pop-Location
$out = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-check-" + [guid]::NewGuid())
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/dark"
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/light" -Theme light
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/larger" -Size 1100x720 -TextSize 1.3
```

For the held-click check, use the [replay command](#replay-an-interaction) with `after/press.json`, motion enabled, `--fps 20 --at 3.95` and `--tree-at` every 0.05 s from 0 to 3.95 s. For `after/flow.json` use 1440 × 900, Normal, `--fps 20 --at 6.6 --tree-at 0.9,1.5,2.2,2.8,3.6,4.7,5.9,6.6`.

## Original evaluation

The sections that follow describe the earlier build, including the measurements, plans and test failures at that time. The current results are [above](#checks-on-the-rebuilt-app).

**Evaluation complete.** The adjustment controls should always describe the selected page. After a change to a duplicate, Clean up showed the copy’s strength on page 1. Choosing Film for the next scan also hid the paper tools for the document already on screen. Both are reproducible with the built-in scanner.

**[Startup also needs attention](#startup-delay-and-layout-shifts).** The HP appeared by name while the app still said “No scanner yet”. About a second later the Scan panel filled in and the instructions expanded across the canvas. At Larger text they ran into Pages.

The strongest visual improvements would be clearer switch labels, alignment and grouping in **Crop and rotate** and **Clean up**. Keep the centered header and translucent Scan pill. Give the light theme special attention. Selected Scan measures only **1.46:1** against its background.

[Approved boards](../artifact-screens/0-P1d-header-D/) · [All ten scan kinds](../artifact-screens/0-P1d-header-D/scan-kinds/) · [App screenshots and trees](#6-app-screenshots-and-trees) · [Screenshot gallery](#screenshot-gallery) · [Discussion and decisions](#7-discussion-and-decisions) · [Proposed priorities](#8-proposed-priorities)

| Check | Result |
|---|---|
| Rust app tests | **24 passed**, including all six workspace tests that were pending at handoff. |
| Four workspaces, unchanged default of 36 px | **64 of 68 passed.** All four failures are the same height assertion. |
| Four workspaces, `-ControlHeight 36.8` | **68 of 68 passed in dark and 68 of 68 in light.** Both dark runs reproduced all four archived PNGs and four trees byte for byte. |
| Separate interaction checks | Reproduced the two page issues, checked keyboard behavior and confirmed clipping at Larger text. [Inputs and results](#interaction-checks) |
| Startup with the HP OfficeJet 5200 | [Two launches, 80 frames](#startup-delay-and-layout-shifts). Discovery and capability checks only. The first ready samples were at 2.75 s and 2.50 s on the capture clock. |
| [First real flatbed scan](#first-real-flatbed-scan) | One page ready in **20.05 s** after the click. The adjustment tabs moved **24 px** when scanning began and the progress bar moved **185.1 px** as the live view appeared. The ADF remains unused. |

**Scope.** This report brings together the earlier evaluation, the supplied conversation, the [design log](../../DESIGN.md#11-decision-log), the local design canvas and the new checks. It distinguishes prior implementation work from findings in this review. The only new materials are this expanded report and supporting test captures and inputs. No application, test harness, design token, user preference or reference installation was edited. Nothing was committed. The working tree on `main` already had changes when this review started.

## 1. Scan sources and test conditions

**The compact source picker currently shows Glass and Feeder.** The [approved Scan board](../artifact-screens/0-P1d-header-D/1-scan.png) uses those words too. The device model distinguishes a flatbed from an automatic document feeder (ADF), but the compact picker uses shorter terms.

| Source in the [device model](../../../shinscan/crates/shinscan-devices/src/lib.rs) | Current full label | Visible short label | Recommended label | Suggested help |
|---|---|---|---|---|
| `Source::Flatbed` | Flatbed | Glass | **Flatbed** | Place the material on the scanner glass. |
| `Source::Adf` | Document feeder | Feeder | **ADF** | Automatic document feeder. Load a stack of pages. |
| `Source::AdfDuplex` | Document feeder (duplex) | Feeder, 2-sided | **ADF (2-sided)** | Automatic document feeder. Scan both sides. |

The full labels appear as help on shortened choices. The [Scan summary](../../../shinscan/app/src/options.rs) also shortens Flatbed and Document feeder. Keep placement instructions such as “on the glass” where they describe the surface. Use **Flatbed** and **ADF** consistently in the selector, summary and accessible names. Spell out “Automatic document feeder” in help.

**Product direction confirmed during review.** ShinScan is a new app with no existing users. There is no backward compatibility requirement. Choose names and behavior for the best scanning workflow. [`main.rs`](../../../shinscan/app/src/main.rs) and [`ui.rs`](../../../shinscan/app/src/ui.rs) currently look for the word `feeder` in labels. Use `Source::Adf` and `Source::AdfDuplex` directly for feeder options, scanning and preview availability. [Preferences](../../../shinscan/app/src/prefs.rs) can store a source identifier independently of the displayed text. No migration or legacy aliases are needed.

**Hardware note from the user, 12 December.** Real documents were loaded on the flatbed and in the ADF. The loaded ADF stack can make **one pass** before someone must reload it manually. After the user authorized real scans, the evaluation included [one flatbed scan](#first-real-flatbed-scan) and **zero ADF passes**. The [device history](../../DESIGN.md#10-hardware--environment) records an HP OfficeJet 5200 with a single-sided ADF. The duplex row above describes devices that offer that capability.

The test scanner offers Glass and Film. Its [Scan screenshot](before-glass/1-scan.png) cannot demonstrate real feeder behavior. The [HP startup capture](startup/normal-3-ready.png) confirms Glass and Feeder in the live picker. The duplex wording comes from the source code. For a future physical evaluation, reserve the loaded stack for one planned run, capture all observations during that run and use the same captured copies for repeat UI comparisons. Recheck loading before any later run. Keep private pages out of this archive.

## 2. What the screenshots show

The chosen direction is **prototype P1 with header D**, selected on 11 December. [All 15 approved PNGs](#6a-where-the-approved-design-screenshots-are) are local. The dark comparisons use 1440 × 900 on both sides. The board shows a three-page invoice example, while the app shows a single synthetic chart. Compare the controls, spacing and information hierarchy. The page content, page count and scanner capabilities differ by design.

| Approved P1d | ShinScan with the same workspace selected |
|---|---|
| [![Crop and rotate board with measured sheet, angle and edge controls](../artifact-screens/0-P1d-header-D/2-crop-and-rotate.png)](../artifact-screens/0-P1d-header-D/2-crop-and-rotate.png) | [![Crop and rotate in ShinScan with Page size first and switches grouped tightly](before-glass/2-crop-and-rotate.png)](before-glass/2-crop-and-rotate.png) |
| [![Clean up board with right-aligned switches, dividers and speck review](../artifact-screens/0-P1d-header-D/3-clean-up.png)](../artifact-screens/0-P1d-header-D/3-clean-up.png) | [![Clean up in ShinScan with inline switches and filters](before-glass/3-clean-up.png)](before-glass/3-clean-up.png) |

### The two adjustment panels

| Element | Approved board | App at Normal text |
|---|---|---|
| Panel | 340 px wide with 28 px insets, 284 px of content | 320 px wide with 12 px insets, 296 px of content. The panel is narrower yet its text lines are longer. |
| Title | About 20 px, semibold, with a muted second line | Inter 16.1 px, weight 500. No second line is drawn. |
| Switch rows | Prominent labels on the left. The 36 × 20 tracks share a right edge 28 px from the window edge. Enabled switches use blue. | Labels are 12.65 px, weight 400. Each 32 × 18 track follows its label by 8 px. Enabled switches use the theme foreground. |
| Grouping | Clean up separates paper, specks and stains with 1 px rules at y = 261 and 539 and about 24 px of space. | “Page”, “Paper” and “Filters” headings, gaps of 10–18 px, no rules. |
| Selection | The chosen segment is lighter than the track. | The chosen segment is nearly black with a thin outline in dark mode. |
| Crop order | Measured size, Straighten, Crop to the sheet, then Page size | Page size first, followed by automatic switches, consistent with the order listed in the [written spec](../header-d.md#7-behaviour). |

The [Clean up tree](before-glass/3-clean-up.tree.json) explains why an alignment test needs to inspect the drawn track. The accessible row already spans 296 px. The four `control` rectangles end between x = 1298.73 and 1321.67, leaving **106–129 px** unused before the current content edge at x = 1428. The [Crop tree](before-glass/2-crop-and-rotate.tree.json) shows **138–154 px** unused. Measure the track within the row and keep the whole labeled row easy to press.

**Subtitle correction.** Clean up already stores “On the original, always undoable”. Crop stores “Of the shown page, from its original”. The board actually says “Found from the sheet’s edges and text lines”. Use detection language only when the page has that evidence. Explain that edits can be changed without rescanning. Check the available undo behavior before promising a universal undo command.

**Controls that need more than styling**

- **Crop and rotate** shows a detected 14 × 21 cm sheet on the board, an angle readout, ±0.05° adjustments, Auto, edge distances in mm and keyboard nudges. The app offers automatic switches and a separate [manual crop tool](../../../shinscan/app/src/crop.rs). A4 in the demo is a placement setting. It does not establish that the chart measured A4.
- **Clean up** shows removed and remaining speck counts, a largest-speck slider and circles on the page. The current strength setting affects both paper cleanup and speck removal. The board’s 0.50 **mm** and the [algorithm’s](../../../shinscan/crates/shinscan-image/src/document.rs) Normal limit of 0.50 **mm²** measure different things. Define what the slider measures before connecting it to the algorithm. Evaluate descreen, grain and sharpening separately for photographs and printed material.

### Header and readability

| Measurement | P1d board or written target | Current app |
|---|---|---|
| Toolbar | 64 px on the board, 56 in the tokens | 64.4 logical px |
| Scan and Export pills | 36 px on the board, 32 in the tokens | 36.8 logical px for all five controls |
| Rounded workspace bar | 48 px on the board | 44.8 px, centered at x ≈ 720 with 4 px padding |
| Adjustment tabs | Written weights 500 and 600 for ordinary and selected text | The four trees report 14.95 px at 400 and 500. Scan uses 16.1 px at 500 in both states. |

[`ui.rs`](../../../shinscan/app/src/ui.rs) combines `1.15 × system text scale × app text size`. At Normal and system scale 1, `32 × 1.15 = 36.8` and `56 × 1.15 = 64.4`. The earlier conclusion that the header is close holds for its geometry. Some padding, panel widths and switch dimensions stay fixed. Display scale changes PNG resolution separately. The [spec](../header-d.md#3-layout) and [tokens](../header-d.tokens.json) still need the base-to-rendered distinction. Keep the selected Scan tint at 30% with its thin ring and the idle tint at 16%.

| Text sampled in actual screenshots | Dark theme · text on fill | Light theme · text on fill |
|---|---|---|
| Selected Scan | [`#ffffff` on `#273453` · 12.34:1](before-glass/1-scan.png) | [`#ffffff` on `#cad6f2` · **1.46:1**](before-glass-light/1-scan.png) |
| Unselected Scan | [`#cbd6fb` on `#1a2131` · 11.14:1](before-glass/3-clean-up.png) | [`#335193` on `#e2e9f8` · 6.30:1](before-glass-light/3-clean-up.png) |
| Clean up paper and ink, Remove dust and specks | [`#7f7f82` on `#09090b` · 4.98:1](before-glass/3-clean-up.png) | [`#8f8f92` on `#ffffff` · **3.23:1**](before-glass-light/3-clean-up.png) |

The [project’s text target](../../DESIGN.md#7a-ui-and-ux-design-v1-2026-12-10) is 4.5:1. These are sample measurements from rendered PNGs using relative sRGB luminance and `(lighter + 0.05) / (darker + 0.05)`. The Scan text sample is at (473, 28) for selected and (472, 29) for idle, with background at (465, 32). The specks label uses (1134, 177) and background (1150, 168). The selected Scan code always asks for white ink. A dark foreground on the pale light-theme tint would keep the approved transparency. The measurements cover these labels and states only.

### Scan, Light and color, page view and Export

| Area | Comparison and implication |
|---|---|
| [Scan board](../artifact-screens/0-P1d-header-D/1-scan.png) · [App](before-glass/1-scan.png) | P1d asks “What are you scanning?”, shows a size outline and suggests quality. The app has four built-in purposes plus saved presets, explicit source, color, dpi, bit depth and multi-item settings. The 300 dpi demo intentionally hides Preview. Film or sufficiently high resolution can show it. The ADF skips preview to avoid consuming sheets. |
| [Light and color board](../artifact-screens/0-P1d-header-D/4-light-and-color.png) · [App](before-glass/4-light-and-color.png) | P1d puts Reset in the heading, then Auto / As scanned, Brightness, Contrast and Warmth. The app offers RGB levels, samplers, black and white points, midtones, curves and context-specific tools. The actual panel still says “Colour” and “Grey” despite the US English workspace title. |
| [Page view](../artifact-screens/2-blocks/PageView.png) | The board puts Single, Split, Side by side and zoom on the page. The app has a Before and after toggle in the tool rail and zoom in the status bar. Keep comparison out of the top bar. |
| [Export board](../artifact-screens/0-P1d-header-D/5-export.png) · [App code](../../../shinscan/app/src/doc.rs) | The mockup offers all pages or this page, file-size choices, destination, estimated size and a redaction notice. The app uses a save dialog, optionally preceded by a [hidden-data review](../../../shinscan/app/src/hidden.rs), and exports all pages. [The format list](../../../shinscan/app/src/jobs.rs) includes PDF, TIFF, PNG and JPEG. The tooltip and written spec omit JPEG. Export is a button. No live save dialog or file output was tested in the UI walkthrough. |
| Overall layout | The board puts Scan on the left and pages along the bottom. The working app and header specification keep pages on the left, settings on the right, a tool rail, the logo and Settings gear. Moving these is a separate layout decision. |

## 3. Interaction findings

### Startup delay and layout shifts

**Reproduced on the HP OfficeJet 5200.** Without any input, the app goes from searching to showing the HP’s name alongside “No scanner yet”, then replaces that warning with a full settings form. The canvas instructions change at the same time. This conflicts with [the design goal of keeping controls in place](../../DESIGN.md#7a-ui-and-ux-design-v1-2026-12-10).

| Searching | Opening the HP | Ready |
|---|---|---|
| [![Normal, searching](startup/normal-1-search.png)](startup/normal-1-search.png) | [![Normal, HP selected but reported missing](startup/normal-2-opening.png)](startup/normal-2-opening.png) | [![Normal, settings and instructions appear](startup/normal-3-ready.png)](startup/normal-3-ready.png) |
| 1440 × 900 · Normal · [0 s tree](startup/normal-1-search.tree.json) | [1.50 s tree](startup/normal-2-opening.tree.json) | 300 dpi · [2.75 s tree](startup/normal-3-ready.tree.json) |
| [![Larger, searching](startup/larger-1-search.png)](startup/larger-1-search.png) | [![Larger, the incorrect warning fills three lines](startup/larger-2-opening.png)](startup/larger-2-opening.png) | [![Larger, instructions spill into Pages and end abruptly](startup/larger-3-ready.png)](startup/larger-3-ready.png) |
| 1100 × 720 · Larger · [0 s tree](startup/larger-1-search.tree.json) | [1.50 s tree](startup/larger-2-opening.tree.json) | 600 dpi · [2.50 s tree](startup/larger-3-ready.tree.json) |

These are the first samples of each state on Rune’s real-time capture clock, at 250 ms intervals. Each row is one headless launch with live scanner discovery. The times exclude part of process startup. Native window placement, time to first paint and time to first input remain unmeasured.

- **What moved.** Replacing the search label with a dropdown pushes the Scanner heading down by 1.2 px at Normal and 4 px at Larger. The search button moves down by 0.6 px and 2 px respectively. At Normal, a two-line warning gives way to 308 px of controls and guidance. The header, panel edges, Scan page and Open files held their positions across all 80 samples.
- **What changed in the middle.** At Normal the centered help line grows from 183 to 615 px and recommends Ctrl+P even though Preview is unavailable at this setting. At Larger it grows from 238 to 799 px in a 580 px canvas. It starts at x = 85 inside Pages and is cut off on the right. Preview appears beside Open files at 600 dpi.
- **What takes time.** [Discovery and opening](../../../shinscan/app/src/jobs.rs) run on workers. The [registry](../../../shinscan/crates/shinscan-devices/src/registry.rs) waits for all discovery backends before merging results, then queries the selected device’s routes in sequence. The two-second discovery argument covers only part of startup. [ShinScan](../../../shinscan/app/src/main.rs) applies saved panel widths and text size up front. [The Scan view](../../../shinscan/app/src/ui.rs) treats missing capabilities during opening as a missing scanner and builds the form only after capabilities arrive.

**Recommended behavior.** Draw the scanner picker and reserve the purpose, source, color and resolution rows on the first frame. Keep them disabled until verified. Show progress once in a fixed position, with distinct searching, opening, ready and failed states. Keep Open files and Settings usable throughout. Wrap the canvas guidance within the available space and mention only actions available for the selected source. Leave room for optional controls without pushing existing buttons around.

**How to judge the fix.** Compare every frame at both sizes. Persistent controls should stay within 1 px of their initial bounds, with no overflow or false warning. Simulate slow, absent and failed devices and a saved ADF selection with automatic feeding off. Time first paint, first usable input and scanner readiness separately in a native launch. Then measure whether opening the remembered device while other discovery finishes improves readiness without changing the user’s selection or dropping supported options.

### First real flatbed scan

**The first click worked.** ShinScan accepted Scan page on the first observation of the HP being ready. The header stayed still through discovery and shifted when scanning began. The progress bar moved again as the live image appeared.

The release app ran headlessly at 1440 × 900 with Normal text and the dark theme. Rune’s local inspector returned 126 accessibility samples at intervals of 180–260 ms. The times below mark the first sample in each state, rounded to hundredths of a second. This single run used a stopwatch started just before launching the process. The earlier startup captures use Rune’s frame clock.

| From launch | From Scan page | First observed state |
|---|---|---|
| 0.98 s | — | Searching. The inspector returned the first UI tree. |
| 1.24 s | — | Settings opened during discovery. The switch for keeping the original was off. |
| 2.19 s | — | Opening the HP OfficeJet 5200. |
| 3.16 s | — | Ready. Flatbed checked, Feeder unchecked, 300 dpi. |
| 3.18 s | 0 s | Sent one click to Scan page. |
| 3.39 s | 0.21 s | Scanning at 300 dpi. Cancel occupied the same rectangle as Scan page. |
| 7.68 s | 4.50 s | Live image area and zoom controls present. Progress read 6%. |
| 22.98 s | 19.80 s | Crop and rotate selected. The page was being prepared. |
| 23.23 s | 20.05 s | Page 1 of 1 ready at 300 dpi. |

| Measurement | Earlier state | Later state | Cause in [the view code](../../../shinscan/app/src/ui.rs) |
|---|---|---|---|
| Crop and rotate tab, left edge | 540.7 px | 564.7 px | The centered header expands when the label changes to “Scanning…”. All three adjustment tabs and Export shift **24 px right**. They return to within 0.5 px of their original positions after the scan. |
| Progress bar, left edge | 1288.0 px at scan start | 1102.9 px with live image | Zoom controls appear on the right, moving progress **185.1 px left**. |
| Image area, left edge | 211.0 px in live view | 261.4 px on the completed page | The editing toolbar takes **50.4 px** from the canvas. Its right edge stays fixed. |

**Suggested fix.** Keep the tab label “Scan” throughout. Put “Scanning…” and progress in the status bar and keep Cancel in the primary action slot. Reserve room for zoom controls. Preserve the live page’s visual center as editing tools appear. Check tab and progress positions within 1 px from the start of a scan through completion, including cancellation.

**Evidence without private content.** The temporary profile had automatic feeding and saving originals off. The output folder was empty after the app closed. Only timings, states and control bounds were recorded for the real page. The image below uses `SHINSCAN_DEMO=live`, a synthetic film chart frozen at 60%. Its [tree](startup/synthetic-live.tree.json) matched all 80 live HP samples for the workspace group, four tabs, Export, Cancel, Open files, progress indicator, both zoom buttons and Fit. Compare the header with the [ready state](startup/normal-3-ready.png). The source choices and page content differ.

[![Synthetic live scan with expanded Scan tab, Cancel and zoom controls](startup/synthetic-live.png)](startup/synthetic-live.png)

### Page edits and the next scan

1. **A duplicate’s cleanup strength follows the user back to page 1.** Start on [page 1 with Normal](before-glass/3-clean-up.png). Duplicate the page and choose [Strong on page 2](interaction-checks/page-copy.png). Select [page 1 again](interaction-checks/page-return.png). The status reads “Page 1 of 2” while Strong is still checked. Page 1 should show Normal. [`load_recipe`](../../../shinscan/app/src/doc.rs) restores a subset of [page options](../../../shinscan/app/src/options.rs). It omits strength, upright, descreen, grain and sharpen. Only strength was reproduced here. A later edit reads the full panel, so a stale value may enter the page’s recipe. This test establishes an incorrect displayed setting. It does not establish a change to the original pixels.
2. **The next source hides tools for the current page.** Start on the glass demo, choose Film for the next scan and click Crop and rotate. [The same printed chart now gets a film hint](interaction-checks/source-switch.png) and the paper controls disappear. [`is_film` and `page_dpi`](../../../shinscan/app/src/panels.rs) consult the next source. The adjustment workspaces should follow the selected page’s source and resolution. Scan should describe the next capture.
3. **Purpose and page size are still coupled in code.** [Document selects A4](../../../shinscan/app/src/options.rs). [Choosing a purpose](../../../shinscan/app/src/purposes.rs) can re-render the shown page via `settle_settings`, and new pages read the same panel through `new_page_shared`. The agreed workflow separates capture defaults, the measured paper size and an optional output frame. The 14 × 21 cm invoice is the useful test case. This finding comes from source review.

### Keyboard, accessibility and Larger text

- **Already corrected in the earlier session.** The [film tree](baseline-user-prefs/tree.json) lists Scan as a tab without selection and three adjustment buttons with checked states. The [glass tree](before-glass/2-crop-and-rotate.tree.json) lists four tabs with one selected, plus an Export button. These are Rune tree observations. A screen reader was not run.
- **Keyboard gap.** With Crop and rotate focused, pressing the Right arrow had no effect. Tab then Enter focused Clean up but left Crop and rotate selected. Tab then Space selected Clean up and opened its panel. The [HTML reference](../header-d.html) activates adjacent tabs with arrow keys. This difference is invisible to the click test.
- **Names and targets.** The [Scan tree](before-glass/1-scan.tree.json) reports values for the scanner, purpose and resolution combo boxes but no individual `name` fields. The first two have labeled parent groups. Verify what is announced on focus. Settings and tool-rail buttons report 26.4 px bounds and the switch rows report 18.4 px height against the project’s 28 px target. Verify effective hit areas separately.
- **Larger text.** With `SHINSCAN_TEXT_SIZE=1.3` the Pages panel remains 190 px wide. [Turn left begins at x = −5.8 and Remove page ends at x = 195.7](interaction-checks/larger.tree.json). The [screenshot](interaction-checks/larger.png) confirms clipped controls. The right panel stays 320 px wide. Evaluate wrapping and the space available for controls at this size before choosing new padding.

## 4. Tests and reproduction

### Standard UI test

The original run used `-ControlHeight 32`. Its four height failures prompted the scale investigation. The unchanged script defaults to 36 with a tolerance of ±0.6 px. The observed 36.8 differs by 0.8. The reruns changed the **command argument only**. All eight dark PNG and JSON files in each rerun matched [`before-glass/`](before-glass/) by SHA-256, so the archive uses that single set for both results.

Run in PowerShell from the repository root. The release executable needs Rune tooling, enabled by the app’s default `dev-tools` feature, and `dxcompiler.dll` beside it. The review used the existing release executable. For a fresh build, run `cargo build --release -j 6` in [`shinscan/`](../../../shinscan/). Run one heavy job at a time.

```powershell
Push-Location shinscan
cargo test --locked --offline --release -j 6 -p shinscan workspace
cargo test --locked --offline --release -j 6 -p shinscan -- --test-threads=2
Pop-Location

$out = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-review-" + [guid]::NewGuid())
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/default"
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/dark" -ControlHeight 36.8
pwsh -NoProfile -File shinscan/tools/ui-test.ps1 -Out "$out/light" -ControlHeight 36.8 -Theme light
```

The first UI command exits 1 on this build. The next two exit 0. Cargo reported six workspace tests passing separately and 24 total for the app package. The six are included in the 24. Two file-driven test helpers exit early without local inputs. No physical scanner or private file was used for these tests. The run covered the app package only.

[`ui-test.ps1`](../../../shinscan/tools/ui-test.ps1) runs one headless process per workspace. It uses `SHINSCAN_DEMO=glass`, temporary `RUNE_PREFS_DIR` and `SHINSCAN_FOLDER`, and `SHINSCAN_REDUCED_MOTION=1`. The glass demo loads a synthetic printed page at 150 dpi. Its next scan is set to 300 dpi. Default arguments include `--size 1440x900 --scale 1 --text-scale 1 --theme dark --settle --at 1.5`. Options are `-Out`, `-Exe`, `-Size`, `-Theme`, `-Scale` and `-ControlHeight`. Without `-Out`, captures go to `docs/ui/app-screens/`. Use a fresh output directory because the script replaces matching files.

The test clicks stable keys, for example `{"type":"click","key":"ws-crop","wait_s":5}`. To exercise Scan it opens Light and color first, then clicks Scan. It moves the pointer away before saving each PNG and tree. Its 17 checks per workspace cover the following.

| Checks | What passes |
|---|---|
| 1–2 | The process exits successfully and a screenshot larger than 10,000 bytes exists. |
| 3–8 | Workspaces toolbar, tab list, four labels in order, exactly one selected, requested selection and three unselected tabs. |
| 9–10 | The `recipe-panel` name and its first heading match the workspace. |
| 11–14 | One Export control, a button in the toolbar, no before/after or original control there, and Scan page only inside Scan. |
| 15–16 | All tabs and Export share a height within tolerance of the expectation. The workspace bar is centered within 1 px. |
| 17 | A characteristic control exists in the panel. Scan has the device picker, Crop has Page size, Clean up has Remove dust and specks, and Light and color has the histogram. |

The script checks file size and tree structure. It does not compare the PNG to the design, measure contrast, navigate by keyboard, switch pages or exercise the export dialog. Those limits explain how both theme runs could pass while the findings above remained visible.

### Replay startup

The standard demo preloads a page and skips the startup sequence. Run this in a fresh PowerShell 7 session at the repository root with the release build described above. The app contacts scanner drivers to discover devices and read capabilities. It receives no clicks, keys, preview or scan request.

```powershell
if (Get-ChildItem Env:SHINSCAN*) { throw 'Use a clean session without SHINSCAN environment variables.' }
$run = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-startup-" + [guid]::NewGuid())
$env:RUNE_PREFS_DIR = Join-Path $run 'prefs'
$env:SHINSCAN_FOLDER = Join-Path $run 'output'
$frames = Join-Path $run 'frames'
New-Item -ItemType Directory -Path $frames,$env:RUNE_PREFS_DIR,$env:SHINSCAN_FOLDER | Out-Null
$times = (0..47 | ForEach-Object { ($_ / 4).ToString([CultureInfo]::InvariantCulture) }) -join ','
& .\shinscan\target\release\shinscan.exe --realtime --size 1440x900 --scale 1 --theme dark `
    --text-scale 1 --fps 4 --frames 48 --out $frames --tree "$run/scan.tree.json" --tree-at $times
```

For the second launch, the review used a separate copy of the first run’s temporary `prefs/ShinScan/prefs.json`. In that copy, `state.text_size` was 1.3 and the HP’s `input.resolution` under `state.capture` was `600 dpi`. The source remained Flatbed and automatic feeding stayed off. The window was 1100 × 720 with 32 frames and indices 0 through 31. Match states by status text, since device timings vary. The [six archived frames and trees](#startup-delay-and-layout-shifts) cover all three states in each run. All 37 ready frames in the first run matched one another by SHA-256, as did all 22 in the second.

### Replay an interaction

The [seven input files](#interaction-checks) use the built-in glass demo. Run this example in a fresh PowerShell session at the repository root. Set `$case` to any name in the table. The coordinate clicks are tied to the archived 1440 × 900 layout.

```powershell
$case = 'page-return'
$inputs = 'docs/ui/ui-test-2026-12-12/interaction-checks'
$run = Join-Path ([IO.Path]::GetTempPath()) ("shinscan-replay-" + [guid]::NewGuid())
$env:RUNE_PREFS_DIR = (New-Item -ItemType Directory -Path "$run/prefs" -Force).FullName
$env:SHINSCAN_FOLDER = (New-Item -ItemType Directory -Path "$run/output" -Force).FullName
$env:SHINSCAN_DEMO = 'glass'
$env:SHINSCAN_REDUCED_MOTION = '1'
$env:SHINSCAN_TEXT_SIZE = if ($case -eq 'larger') { '1.3' } else { '1' }
$argsToRun = @(
  '--script', "$inputs/$case.json", '--at', '2.1', '--settle',
  '--tree', "$run/$case.tree.json", '--snap', "$run/$case.png",
  '--size', '1440x900', '--scale', '1', '--theme', 'dark', '--text-scale', '1'
)
& ./shinscan/target/release/shinscan.exe @argsToRun
```

## 5. Earlier work and tooling decisions

The original task was to assess the two projects below, add a real-app test and compare the result with P1d before making visual changes. The first session added tests and corrected the tab semantics. The user then stopped implementation at evaluation and requested one Markdown record with the screenshots and discussion. This follow-up verified those results and expanded the evidence.

| Project discussed | Decision recorded in the first evaluation |
|---|---|
| [vercel-labs/ui](https://github.com/vercel-labs/ui) | Its TypeScript UI SDK handles focus, navigation, selection, dismissal, popups and drag and drop for web frameworks. The adapters target React, Vue, Svelte, Solid, Web Components and Angular. ShinScan uses native Rust and Rune. The useful idea from `@ui-sdk/core/testing` was to check roles, names, selection and keys against the expected widget pattern. It supplied no design measurements. |
| [anomalyco/tear](https://github.com/anomalyco/tear) | A Rust toolkit for deterministic, model-based testing of ordering, timing and state. It can shrink and replay failures. Candidate uses include duplicate/edit/select sequences, undo, jobs and device failover. Rune already captures pixels and accessibility trees. Tear was left uninstalled. |

The first review recorded UI SDK as a beta under Apache-2.0 and Tear under MIT. Its notes on Tear included clock and scheduler control, property tests, replay with `tear view`, and exit codes 0 (pass), 1 (fail), 2 (inconclusive) and 3 (error). These are historical notes from that review. Neither package was needed for the checks here.

### What changed before this review

| Earlier file | Purpose |
|---|---|
| [`workspace.rs`](../../../shinscan/app/src/workspace.rs) | One table of names, tab keys, scroll keys, subtitles and help. `SCAN`, `CROP`, `CLEAN`, `LIGHT`, `get`, `index` and `adjust` centralize the mapping. Out-of-range indices clamp to the last workspace. |
| [`ui.rs`](../../../shinscan/app/src/ui.rs) | `top_bar` uses the table and sets the keys and selected states on all four tabs. Export has key `export` and remains a button. |
| [`panels.rs`](../../../shinscan/app/src/panels.rs) | `recipe_panel` gets the title and scroll key from the table. The subtitle strings are still unused. |
| [`main.rs`](../../../shinscan/app/src/main.rs) and [`doc.rs`](../../../shinscan/app/src/doc.rs) | The named `workspace::CROP` replaces the numeric destination. The glass demo added in `main.rs` makes paper controls testable. |
| [`ui-test.ps1`](../../../shinscan/tools/ui-test.ps1) | Drives the release executable with Rune’s `--script`, `--snap` and `--tree`. The previous session recorded a successful release build. |
| [Design log §11](../../DESIGN.md#11-decision-log) | Already points to this file. Its “not yet run” note describes the first session. The results in §4 supersede that status. |

| Workspace | Tab key | Scroll key |
|---|---|---|
| Scan | `ws-scan` | `scan-scroll` |
| Crop and rotate | `ws-crop` | `crop-scroll` |
| Clean up | `ws-clean` | `clean-scroll` |
| Light and color | `ws-light` | `recipe-scroll` |

The six Rust tests cover order, panel mapping and clamping, skipping Scan when enumerating adjustments, unique stable keys, the two nonempty subtitles and sentence case with US spelling. The spelling test covers the workspace table only. It cannot catch “Colour” deeper in the panel.

## 6. App screenshots and trees

This folder now contains **131 app PNGs, 148 JSON trees, 51 JSON input scripts and one MP4**. The [startup/](startup/) folder holds the [six startup frames](#startup-delay-and-layout-shifts), the [synthetic live example](#first-real-flatbed-scan) and their matching trees. The [after/](after/) folder holds the implementation comparisons. The [after-stable/](after-stable/) folder includes the two-state header comparison and a second capture of each workspace.

| Workspace | [First film run](baseline-user-prefs/) | [Glass · dark](before-glass/) | [Glass · light](before-glass-light/) |
|---|---|---|---|
| Scan | [scan.png](baseline-user-prefs/scan.png) · [tree](baseline-user-prefs/tree.json) | [PNG](before-glass/1-scan.png) · [tree](before-glass/1-scan.tree.json) | [PNG](before-glass-light/1-scan.png) · [tree](before-glass-light/1-scan.tree.json) |
| Crop and rotate | [crop.png](baseline-user-prefs/crop.png) · [tree](baseline-user-prefs/crop-tree.json) · [click](baseline-user-prefs/crop.json) | [PNG](before-glass/2-crop-and-rotate.png) · [tree](before-glass/2-crop-and-rotate.tree.json) | [PNG](before-glass-light/2-crop-and-rotate.png) · [tree](before-glass-light/2-crop-and-rotate.tree.json) |
| Clean up | [clean.png](baseline-user-prefs/clean.png) · [tree](baseline-user-prefs/clean-tree.json) · [click](baseline-user-prefs/clean.json) | [PNG](before-glass/3-clean-up.png) · [tree](before-glass/3-clean-up.tree.json) | [PNG](before-glass-light/3-clean-up.png) · [tree](before-glass-light/3-clean-up.tree.json) |
| Light and color | [light.png](baseline-user-prefs/light.png) · [tree](baseline-user-prefs/light-tree.json) · [click](baseline-user-prefs/light.json) | [PNG](before-glass/4-light-and-color.png) · [tree](before-glass/4-light-and-color.tree.json) | [PNG](before-glass-light/4-light-and-color.png) · [tree](before-glass-light/4-light-and-color.tree.json) |

- **Film baseline.** `SHINSCAN_DEMO=1`, 2880 × 1800 PNGs at 2×, before the role correction. Scan was the opening state and has no click script. The other three clicks used coordinates and captured tooltips. Film hides the paper controls. Here `light.png` means Light and color in the dark theme.
- **Correction to the earlier notes.** The handoff described the film run as using saved Large text. Its trees report the same 36.8 px control height, 64.4 px row and 16.1 px heading as the Normal glass run. [`prefs::load`](../../../shinscan/app/src/prefs.rs) uses in-memory preferences in demo mode unless a preferences folder is supplied. The folder name is historical. The files verify 2× output and do not establish that the user’s saved Large setting was active.
- **Glass comparisons.** `SHINSCAN_DEMO=glass`, isolated settings, 1440 × 900 at 1×. Dark is the existing baseline after the role fix, before any visual work. Light is the companion run from this review. There is no “after redesign” set.

### Interaction checks

[`interaction-checks/`](interaction-checks/) contains the seven exact replay inputs and their final trees. The first four include screenshots. The keyboard checks use the focused and selected states in the trees.

| Replay input | Sequence and observation | Evidence |
|---|---|---|
| [`page-copy`](interaction-checks/page-copy.json) | Duplicate page 1 and set the copy to Strong. | [PNG](interaction-checks/page-copy.png) · [tree](interaction-checks/page-copy.tree.json) |
| [`page-return`](interaction-checks/page-return.json) | Repeat and return to page 1. Strong still appears selected. | [PNG](interaction-checks/page-return.png) · [tree](interaction-checks/page-return.tree.json) |
| [`source-switch`](interaction-checks/source-switch.json) | Select Film, then Crop and rotate. The existing paper page gets a film hint. | [PNG](interaction-checks/source-switch.png) · [tree](interaction-checks/source-switch.tree.json) |
| [`larger`](interaction-checks/larger.json) | Open Clean up at Larger. Both ends of the Pages toolbar extend past its panel. | [PNG](interaction-checks/larger.png) · [tree](interaction-checks/larger.tree.json) |
| [`arrow-right`](interaction-checks/arrow-right.json) | From Crop, Right leaves focus and selection on Crop. | [tree](interaction-checks/arrow-right.tree.json) |
| [`tab-enter`](interaction-checks/tab-enter.json) | From Crop, Tab then Enter leaves focus on Clean up and selection on Crop. | [tree](interaction-checks/tab-enter.tree.json) |
| [`tab-space`](interaction-checks/tab-space.json) | From Crop, Tab then Space selects Clean up and shows its panel. | [tree](interaction-checks/tab-space.tree.json) |

## 6a. Where the approved design screenshots are

**[`docs/ui/artifact-screens/0-P1d-header-D/`](../artifact-screens/0-P1d-header-D/)** is the primary visual reference. The [canvas index](../artifact-screens/README.md) records the source as the owner-only [ShinScan redesign alternatives](https://claude.ai/artifact/TUojD3rBwYab6m7KHF4UGQ) canvas, version `1797005052-35d0`, rendered on 11 December. The evaluation used its local files. All 15 images are 1440 × 900. The first four show workspaces. The fifth shows an action dialog.

| Approved PNG | What to compare |
|---|---|
| [1-scan.png](../artifact-screens/0-P1d-header-D/1-scan.png) | Source, kind, expected outline and quality |
| [2-crop-and-rotate.png](../artifact-screens/0-P1d-header-D/2-crop-and-rotate.png) | Measured size, angle, edge distances and framing |
| [3-clean-up.png](../artifact-screens/0-P1d-header-D/3-clean-up.png) | Paper and ink, speck review and stains |
| [4-light-and-color.png](../artifact-screens/0-P1d-header-D/4-light-and-color.png) | Histogram, color mode and light controls |
| [5-export.png](../artifact-screens/0-P1d-header-D/5-export.png) | Three-page export form with format, range, size and redaction information |

### All ten “What are you scanning?” choices

The [`scan-kinds/` folder](../artifact-screens/0-P1d-header-D/scan-kinds/) shows the selected kind, expected outline on the glass and placement instructions. These describe the design intent. They do not prove that the app can detect each kind. The canvas sometimes uses the first words of the size hint as the outline label.

| Approved PNG | Choice | Size or behavior discussed |
|---|---|---|
| [00-detect.png](../artifact-screens/0-P1d-header-D/scan-kinds/00-detect.png) | Detect it for me | Any size and position. Estimate the edges after the scan. |
| [01-document.png](../artifact-screens/0-P1d-header-D/scan-kinds/01-document.png) | Letter or document | A4 or Letter by region. Show a corner placement guide. |
| [02-invoice.png](../artifact-screens/0-P1d-header-D/scan-kinds/02-invoice.png) | Invoice or form | Variable sizes including a 14 × 21 cm carnet. The board says “any size”. |
| [03-receipt.png](../artifact-screens/0-P1d-header-D/scan-kinds/03-receipt.png) | Receipt | 57 or 80 mm wide. Measure the length and account for faded ink. |
| [04-id-card.png](../artifact-screens/0-P1d-header-D/scan-kinds/04-id-card.png) | ID or bank card | 85.6 × 54 mm. Pair the front and back on one page. |
| [05-passport.png](../artifact-screens/0-P1d-header-D/scan-kinds/05-passport.png) | Passport | 125 × 88 mm photo page. Show the facing page and allow for the spine. |
| [06-photo.png](../artifact-screens/0-P1d-header-D/scan-kinds/06-photo.png) | Photo | Examples include 10 × 15 and 13 × 18 cm. Multiple prints may be separate pages. |
| [07-book.png](../artifact-screens/0-P1d-header-D/scan-kinds/07-book.png) | Book or magazine | One page at a time with the spine curve handled separately. |
| [08-business-card.png](../artifact-screens/0-P1d-header-D/scan-kinds/08-business-card.png) | Business card | Examples include 85 × 55 mm, 3.5 × 2 in and 91 × 55 mm. |
| [09-film.png](../artifact-screens/0-P1d-header-D/scan-kinds/09-film.png) | Film or slides | 35 mm or 120 film, holder and negative handling. |

### Header D reference files

| File | How to use it |
|---|---|
| [header-d.md](../header-d.md) | Written layout, states, interaction rules, keyboard shortcuts, access and proposed responsive behavior. |
| [header-d.tokens.json](../header-d.tokens.json) | Unscaled dimensions, colors, typography, labels and behavior. |
| [header-d.html](../header-d.html) | Standalone interactive header reference. The body below it is a placeholder. |
| [header-d.png](../header-d.png) | Real-app capture from 11 December, 3000 × 1900. The earlier notes identify Large text. Use the glass trees for measurements. |

### Other boards and earlier app versions

These folders explain alternatives and individual features. Only the P1d folder above defines the chosen visual direction. SHA-256 confirms two repeated images. `1-scan.png` is identical to `02-invoice.png`, and `2-crop-and-rotate.png` is identical to `P1d-icon-ends.png`.

| Folder | Linked files |
|---|---|
| [1-prototypes](../artifact-screens/1-prototypes/) · P1 with headers A, B and D | [P1-workspaces.png](../artifact-screens/1-prototypes/P1-workspaces.png) · [P1b-pipeline.png](../artifact-screens/1-prototypes/P1b-pipeline.png) · [P1d-icon-ends.png](../artifact-screens/1-prototypes/P1d-icon-ends.png) |
| [1-prototypes](../artifact-screens/1-prototypes/) · P2 modes and rail | [P2-modes-rail.png](../artifact-screens/1-prototypes/P2-modes-rail.png) · [P2-capture.png](../artifact-screens/1-prototypes/P2-capture.png) · [P2-develop-clean.png](../artifact-screens/1-prototypes/P2-develop-clean.png) · [P2-develop-color.png](../artifact-screens/1-prototypes/P2-develop-color.png) · [P2-export-dialog.png](../artifact-screens/1-prototypes/P2-export-dialog.png) |
| [2-blocks](../artifact-screens/2-blocks/) · individual components | [PageView.png](../artifact-screens/2-blocks/PageView.png) · [Tools.png](../artifact-screens/2-blocks/Tools.png) · [ExportForm.png](../artifact-screens/2-blocks/ExportForm.png) |
| [3-header-sketch](../artifact-screens/3-header-sketch/) · early styles | [H1-header-styles.png](../artifact-screens/3-header-sketch/H1-header-styles.png) |
| [4-first-designs](../artifact-screens/4-first-designs/) · layouts | [Main.png](../artifact-screens/4-first-designs/Main.png) · [A1-page-panel.png](../artifact-screens/4-first-designs/A1-page-panel.png) · [A2-recipe-stack.png](../artifact-screens/4-first-designs/A2-recipe-stack.png) · [A3-icon-rail.png](../artifact-screens/4-first-designs/A3-icon-rail.png) · [A4-steps.png](../artifact-screens/4-first-designs/A4-steps.png) · [A5-floating.png](../artifact-screens/4-first-designs/A5-floating.png) · [A6-fix-chips.png](../artifact-screens/4-first-designs/A6-fix-chips.png) |
| [4-first-designs](../artifact-screens/4-first-designs/) · tools and tasks | [B1-crop-tool.png](../artifact-screens/4-first-designs/B1-crop-tool.png) · [B2-spot-review.png](../artifact-screens/4-first-designs/B2-spot-review.png) · [B3-colour-light.png](../artifact-screens/4-first-designs/B3-colour-light.png) · [C1-feeder-session.png](../artifact-screens/4-first-designs/C1-feeder-session.png) · [C2-export.png](../artifact-screens/4-first-designs/C2-export.png) · [S1-size-picker.png](../artifact-screens/4-first-designs/S1-size-picker.png) |
| [Earlier app captures](../) · v1, live scanning and feeder | [shinscan-v1-dark.png](../shinscan-v1-dark.png) · [shinscan-v1-light.png](../shinscan-v1-light.png) · [shinscan-live-scan.png](../shinscan-live-scan.png) · [shinscan-v2-feeder.png](../shinscan-v2-feeder.png) · [feeder-test-result.png](../feeder-test-result.png) |
| [Earlier panels](../) · styling, sliders and Scan / Adjust | [shadcn-style-panels.png](../shadcn-style-panels.png) · [g10-shadcn-sliders.png](../g10-shadcn-sliders.png) · [panel-scan-adjust-tabs.png](../panel-scan-adjust-tabs.png) |
| [Temporary branding](../../../shinscan/app/assets/) · source, header and app icon | [logo-source.png](../../../shinscan/app/assets/logo-source.png) · [logo-64.png](../../../shinscan/app/assets/logo-64.png) · [logo-512.png](../../../shinscan/app/assets/logo-512.png) |

<details>
<summary>Earlier engineering screenshots, experiment scripts and printable test documents</summary>

These 30 PNGs document the engineering experiments and M1. They are separate from the design canvas and the real-app UI comparisons above.

| Group | Linked files |
|---|---|
| [M1 and the first viewer experiment](../../../spikes/screenshots/) | [shinscan-m1.png](../../../spikes/screenshots/shinscan-m1.png) · [spike1-egui.png](../../../spikes/screenshots/spike1-egui.png) · [spike1-rune.png](../../../spikes/screenshots/spike1-rune.png) |
| [Six-framework comparison](../../../spikes/screenshots/) | [spike2-egui.png](../../../spikes/screenshots/spike2-egui.png) · [spike2-rune.png](../../../spikes/screenshots/spike2-rune.png) · [spike2-iced.png](../../../spikes/screenshots/spike2-iced.png) · [spike2-slint.png](../../../spikes/screenshots/spike2-slint.png) · [spike2-gpui.png](../../../spikes/screenshots/spike2-gpui.png) · [spike2-gpuice.png](../../../spikes/screenshots/spike2-gpuice.png) |
| [G3 startup](../../rune-gaps/G3-startup.md) | [defer.png](../../../spikes/rune-g3/defer.png) |
| [G5 settings](../../rune-gaps/G5-settings-panel.md) | [g5-settings.png](../../../spikes/screenshots/g5-settings.png) · [g5-settings-edit.png](../../../spikes/screenshots/g5-settings-edit.png) · [g5-settings-output.png](../../../spikes/screenshots/g5-settings-output.png) · [g5-settings-search.png](../../../spikes/screenshots/g5-settings-search.png) |
| [G6 levels and curves](../../rune-gaps/G6-plots-curves.md) | [g6-curves.png](../../../spikes/screenshots/g6-curves.png) · [g6-curves-edited.png](../../../spikes/screenshots/g6-curves-edited.png) |
| [G7 default and scrubbing](../../../spikes/rune-scrub-dock-g7/shots/) · [input](../../../spikes/rune-scrub-dock-g7/scripts/scrub.json) | [default.png](../../../spikes/rune-scrub-dock-g7/shots/default.png) · [scrub-0.65.png](../../../spikes/rune-scrub-dock-g7/shots/scrub-0.65.png) · [scrub-3.25.png](../../../spikes/rune-scrub-dock-g7/shots/scrub-3.25.png) · [scrub-8.0.png](../../../spikes/rune-scrub-dock-g7/shots/scrub-8.0.png) |
| [G7 docking](../../../spikes/rune-scrub-dock-g7/shots/) · [input](../../../spikes/rune-scrub-dock-g7/scripts/dock.json) | [dock-0.8.png](../../../spikes/rune-scrub-dock-g7/shots/dock-0.8.png) · [dock-1.7.png](../../../spikes/rune-scrub-dock-g7/shots/dock-1.7.png) · [dock-2.2.png](../../../spikes/rune-scrub-dock-g7/shots/dock-2.2.png) · [dock-2.9.png](../../../spikes/rune-scrub-dock-g7/shots/dock-2.9.png) · [dock-4.1.png](../../../spikes/rune-scrub-dock-g7/shots/dock-4.1.png) · [dock-4.5.png](../../../spikes/rune-scrub-dock-g7/shots/dock-4.5.png) · [dock-5.3.png](../../../spikes/rune-scrub-dock-g7/shots/dock-5.3.png) · [dock-6.4.png](../../../spikes/rune-scrub-dock-g7/shots/dock-6.4.png) · [dock-7.6.png](../../../spikes/rune-scrub-dock-g7/shots/dock-7.6.png) · [dock-8.3.png](../../../spikes/rune-scrub-dock-g7/shots/dock-8.3.png) |

The [Rune investigations](../../rune-gaps.md) cover panel performance, startup, settings, GPU rendering, [scrubbing and docking](../../rune-gaps/G7-scrub-dock.md), [slider styling](../../rune-gaps/G10-shadcn-look.md) and open issues. The [print guide](../../print/README.md) describes the [six-page feeder test](../../print/shinscan-feeder-test.pdf) and [flatbed chart](../../print/shinscan-chart.pdf). The [original chart](../../test-chart/shinscan-test-chart-v1.pdf) is archived separately.

</details>

### Screenshot gallery

The [implementation comparisons](#updated-screenshots), [earlier panels](#2-what-the-screenshots-show), [startup sequence](#startup-delay-and-layout-shifts) and [synthetic live scan](#first-real-flatbed-scan) appear above. Expand a group below to see the rest of the 213 PNGs in place. The file tables also work in viewers that do not support expandable sections.

<details>
<summary>Scan, Light and color and Export</summary>

|   |   |
|---|---|
| Scan board<br>![Scan board](../artifact-screens/0-P1d-header-D/1-scan.png) | Scan in the app<br>![Scan in the app](before-glass/1-scan.png) |
| Light and color board<br>![Light and color board](../artifact-screens/0-P1d-header-D/4-light-and-color.png) | Light and color in the app<br>![Light and color in the app](before-glass/4-light-and-color.png) |
| Export board<br>![Export board](../artifact-screens/0-P1d-header-D/5-export.png) | Export form component from the canvas<br>![Export form component from the canvas](../artifact-screens/2-blocks/ExportForm.png) |

</details>

<details>
<summary>All ten approved Scan choices</summary>

|   |   |
|---|---|
| Detect it for me<br>![Detect it for me](../artifact-screens/0-P1d-header-D/scan-kinds/00-detect.png) | Letter or document<br>![Letter or document](../artifact-screens/0-P1d-header-D/scan-kinds/01-document.png) |
| Invoice or form<br>![Invoice or form](../artifact-screens/0-P1d-header-D/scan-kinds/02-invoice.png) | Receipt<br>![Receipt](../artifact-screens/0-P1d-header-D/scan-kinds/03-receipt.png) |
| ID or bank card<br>![ID or bank card](../artifact-screens/0-P1d-header-D/scan-kinds/04-id-card.png) | Passport<br>![Passport](../artifact-screens/0-P1d-header-D/scan-kinds/05-passport.png) |
| Photo<br>![Photo](../artifact-screens/0-P1d-header-D/scan-kinds/06-photo.png) | Book or magazine<br>![Book or magazine](../artifact-screens/0-P1d-header-D/scan-kinds/07-book.png) |
| Business card<br>![Business card](../artifact-screens/0-P1d-header-D/scan-kinds/08-business-card.png) | Film or slides<br>![Film or slides](../artifact-screens/0-P1d-header-D/scan-kinds/09-film.png) |

</details>

<details>
<summary>App captures from the film baseline and the light theme</summary>

| Film · dark theme at 2× | Glass · light theme at 1× |
|---|---|
| `scan.png`<br>![scan](baseline-user-prefs/scan.png) | `1-scan.png`<br>![1 scan](before-glass-light/1-scan.png) |
| `crop.png`<br>![crop](baseline-user-prefs/crop.png) | `2-crop-and-rotate.png`<br>![2 crop and rotate](before-glass-light/2-crop-and-rotate.png) |
| `clean.png`<br>![clean](baseline-user-prefs/clean.png) | `3-clean-up.png`<br>![3 clean up](before-glass-light/3-clean-up.png) |
| `light.png`<br>![light](baseline-user-prefs/light.png) | `4-light-and-color.png`<br>![4 light and color](before-glass-light/4-light-and-color.png) |

</details>

<details>
<summary>Page selection, source switching and Larger text</summary>

|   |   |
|---|---|
| Page 2 set to Strong<br>![Page 2 set to Strong](interaction-checks/page-copy.png) | Page 1 still showing Strong<br>![Page 1 still showing Strong](interaction-checks/page-return.png) |
| Film hint on the paper page<br>![Film hint on the paper page](interaction-checks/source-switch.png) | Clipped page actions at Larger<br>![Clipped page actions at Larger](interaction-checks/larger.png) |

</details>

<details>
<summary>Other prototypes, page view, tools and early headers</summary>

|   |   |
|---|---|
| `P1-workspaces.png`<br>![P1 workspaces](../artifact-screens/1-prototypes/P1-workspaces.png) | `P1b-pipeline.png`<br>![P1b pipeline](../artifact-screens/1-prototypes/P1b-pipeline.png) |
| `P1d-icon-ends.png`<br>![P1d icon ends](../artifact-screens/1-prototypes/P1d-icon-ends.png) | `P2-capture.png`<br>![P2 capture](../artifact-screens/1-prototypes/P2-capture.png) |
| `P2-develop-clean.png`<br>![P2 develop clean](../artifact-screens/1-prototypes/P2-develop-clean.png) | `P2-develop-color.png`<br>![P2 develop color](../artifact-screens/1-prototypes/P2-develop-color.png) |
| `P2-export-dialog.png`<br>![P2 export dialog](../artifact-screens/1-prototypes/P2-export-dialog.png) | `P2-modes-rail.png`<br>![P2 modes rail](../artifact-screens/1-prototypes/P2-modes-rail.png) |
| `PageView.png`<br>![PageView](../artifact-screens/2-blocks/PageView.png) | `Tools.png`<br>![Tools](../artifact-screens/2-blocks/Tools.png) |
| `H1-header-styles.png`<br>![H1 header styles](../artifact-screens/3-header-sketch/H1-header-styles.png) |   |

</details>

<details>
<summary>First design round</summary>

|   |   |   |
|---|---|---|
| `A1-page-panel.png`<br>![A1 page panel](../artifact-screens/4-first-designs/A1-page-panel.png) | `A2-recipe-stack.png`<br>![A2 recipe stack](../artifact-screens/4-first-designs/A2-recipe-stack.png) | `A3-icon-rail.png`<br>![A3 icon rail](../artifact-screens/4-first-designs/A3-icon-rail.png) |
| `A4-steps.png`<br>![A4 steps](../artifact-screens/4-first-designs/A4-steps.png) | `A5-floating.png`<br>![A5 floating](../artifact-screens/4-first-designs/A5-floating.png) | `A6-fix-chips.png`<br>![A6 fix chips](../artifact-screens/4-first-designs/A6-fix-chips.png) |
| `B1-crop-tool.png`<br>![B1 crop tool](../artifact-screens/4-first-designs/B1-crop-tool.png) | `B2-spot-review.png`<br>![B2 spot review](../artifact-screens/4-first-designs/B2-spot-review.png) | `B3-colour-light.png`<br>![B3 colour light](../artifact-screens/4-first-designs/B3-colour-light.png) |
| `C1-feeder-session.png`<br>![C1 feeder session](../artifact-screens/4-first-designs/C1-feeder-session.png) | `C2-export.png`<br>![C2 export](../artifact-screens/4-first-designs/C2-export.png) | `Main.png`<br>![Main](../artifact-screens/4-first-designs/Main.png) |
| `S1-size-picker.png`<br>![S1 size picker](../artifact-screens/4-first-designs/S1-size-picker.png) |   |   |

</details>

<details>
<summary>Earlier app versions, panel studies and branding</summary>

|   |   |   |
|---|---|---|
| `feeder-test-result.png`<br>![feeder test result](../feeder-test-result.png) | `g10-shadcn-sliders.png`<br>![g10 shadcn sliders](../g10-shadcn-sliders.png) | `header-d.png`<br>![header d](../header-d.png) |
| `panel-scan-adjust-tabs.png`<br>![panel scan adjust tabs](../panel-scan-adjust-tabs.png) | `shadcn-style-panels.png`<br>![shadcn style panels](../shadcn-style-panels.png) | `shinscan-live-scan.png`<br>![shinscan live scan](../shinscan-live-scan.png) |
| `shinscan-v1-dark.png`<br>![shinscan v1 dark](../shinscan-v1-dark.png) | `shinscan-v1-light.png`<br>![shinscan v1 light](../shinscan-v1-light.png) | `shinscan-v2-feeder.png`<br>![shinscan v2 feeder](../shinscan-v2-feeder.png) |
| `logo-512.png`<br>![logo 512](../../../shinscan/app/assets/logo-512.png) | `logo-64.png`<br>![logo 64](../../../shinscan/app/assets/logo-64.png) | `logo-source.png`<br>![logo source](../../../shinscan/app/assets/logo-source.png) |

</details>

<details>
<summary>M1, viewers, startup, settings and curves</summary>

|   |   |   |
|---|---|---|
| `g5-settings-edit.png`<br>![g5 settings edit](../../../spikes/screenshots/g5-settings-edit.png) | `g5-settings-output.png`<br>![g5 settings output](../../../spikes/screenshots/g5-settings-output.png) | `g5-settings-search.png`<br>![g5 settings search](../../../spikes/screenshots/g5-settings-search.png) |
| `g5-settings.png`<br>![g5 settings](../../../spikes/screenshots/g5-settings.png) | `g6-curves-edited.png`<br>![g6 curves edited](../../../spikes/screenshots/g6-curves-edited.png) | `g6-curves.png`<br>![g6 curves](../../../spikes/screenshots/g6-curves.png) |
| `shinscan-m1.png`<br>![shinscan m1](../../../spikes/screenshots/shinscan-m1.png) | `spike1-egui.png`<br>![spike1 egui](../../../spikes/screenshots/spike1-egui.png) | `spike1-rune.png`<br>![spike1 rune](../../../spikes/screenshots/spike1-rune.png) |
| `spike2-egui.png`<br>![spike2 egui](../../../spikes/screenshots/spike2-egui.png) | `spike2-gpui.png`<br>![spike2 gpui](../../../spikes/screenshots/spike2-gpui.png) | `spike2-gpuice.png`<br>![spike2 gpuice](../../../spikes/screenshots/spike2-gpuice.png) |
| `spike2-iced.png`<br>![spike2 iced](../../../spikes/screenshots/spike2-iced.png) | `spike2-rune.png`<br>![spike2 rune](../../../spikes/screenshots/spike2-rune.png) | `spike2-slint.png`<br>![spike2 slint](../../../spikes/screenshots/spike2-slint.png) |
| `defer.png`<br>![defer](../../../spikes/rune-g3/defer.png) |   |   |

</details>

<details>
<summary>Scrubbing and docking experiments</summary>

|   |   |   |
|---|---|---|
| `default.png`<br>![default](../../../spikes/rune-scrub-dock-g7/shots/default.png) | `dock-0.8.png`<br>![dock 0.8](../../../spikes/rune-scrub-dock-g7/shots/dock-0.8.png) | `dock-1.7.png`<br>![dock 1.7](../../../spikes/rune-scrub-dock-g7/shots/dock-1.7.png) |
| `dock-2.2.png`<br>![dock 2.2](../../../spikes/rune-scrub-dock-g7/shots/dock-2.2.png) | `dock-2.9.png`<br>![dock 2.9](../../../spikes/rune-scrub-dock-g7/shots/dock-2.9.png) | `dock-4.1.png`<br>![dock 4.1](../../../spikes/rune-scrub-dock-g7/shots/dock-4.1.png) |
| `dock-4.5.png`<br>![dock 4.5](../../../spikes/rune-scrub-dock-g7/shots/dock-4.5.png) | `dock-5.3.png`<br>![dock 5.3](../../../spikes/rune-scrub-dock-g7/shots/dock-5.3.png) | `dock-6.4.png`<br>![dock 6.4](../../../spikes/rune-scrub-dock-g7/shots/dock-6.4.png) |
| `dock-7.6.png`<br>![dock 7.6](../../../spikes/rune-scrub-dock-g7/shots/dock-7.6.png) | `dock-8.3.png`<br>![dock 8.3](../../../spikes/rune-scrub-dock-g7/shots/dock-8.3.png) | `scrub-0.65.png`<br>![scrub 0.65](../../../spikes/rune-scrub-dock-g7/shots/scrub-0.65.png) |
| `scrub-3.25.png`<br>![scrub 3.25](../../../spikes/rune-scrub-dock-g7/shots/scrub-3.25.png) | `scrub-8.0.png`<br>![scrub 8.0](../../../spikes/rune-scrub-dock-g7/shots/scrub-8.0.png) |   |

</details>

## 7. Discussion and decisions

This is a summary of the discussion supplied with the request and the decisions recorded in [DESIGN.md](../../DESIGN.md). The design history distinguishes the user’s choices, earlier experiments and open questions.

### 10 December · Purpose of ShinScan

- **One document workflow.** Replace the sequence of scanning, cleaning in Photoshop and redacting in Acrobat. Keep the best original the scanner delivers. Store edits per page and render copies from the original. Manual cleanup, paper and ink sampling, framing, individual redaction boxes and export all contribute to that goal. Redaction applies to exported copies. The original still contains the original content.
- **Physical size matters.** A receipt can sit centered on A4 at its real size. Framing should keep every printed mark. Automatic straightening starts off because resampling can soften text. Quarter turns, placement and crop should avoid unnecessary resampling.
- **Framework and feel.** The project chose Rust and Rune for its Windows GPU image path, controls and headless tools. The user prioritized responsiveness when panels open and sliders move, a nonblocking scanner and polished visuals over raw frame rate. The [first two experiments](../../DESIGN.md#9-spikes) informed that choice. The user liked the shadcn look, prompting flat buttons and ringed sliders.
- **What the feeder taught us.** The HP test history includes a reversed stack, faint printing through the back, pages padded to legal length, printed edge marks, rotated sheets and a nearly blank page that should be kept. These led to paper sensing, waiting for paper, back-of-sheet warnings, content-aware framing and orientation checks. The original test set missed the intended blank sheet. Auto-start on insertion and a genuinely blank sheet remain separate hardware questions.
- **Layout evolved.** The first version mixed the next scan with changes to the current page. The second added a document list, per-page tools and export. The pages list felt narrow, leading to resizable panels. The compact “Glass” and “Feeder” wording came from a period when longer labels were clipped in a popover.

### 11 December · The workspace design

- **Capture versus adjustment.** The user wanted scan settings together, then pointed out that dust, page size, rotation and cleanup can all change after scanning. The resulting rule puts only choices that require another scanner pass in Scan. Page edits belong to the selected page. The app should let people add, reorder, discard, edit and export pages at any time.
- **Workspaces won.** P1 was chosen. P2’s Capture / Develop modes with an icon rail were the runner-up. The guided P3 flow was dropped because scanning and exporting are rarely a single straight sequence. Early favorites included the draggable comparison in A4, the A3 rail, S1’s size picker, B2’s speck circles and threshold, B3’s level markers and C2’s export form.
- **Header D.** Scan, Crop and rotate, Clean up, Light and color and Export belong in one centered rounded bar. The user liked the labeled ends and translucent Scan selection. Distant corner actions, icon-only ends, arrow-shaped steps and a top-bar comparison control were rejected. Use sentence case and US English. The app logo is temporary. The name alternatives Retouch, Repair, Tone and Adjust were discussed but never chosen.
- **Scan opens settings.** Scan page starts capture. Ctrl+Enter scans from any workspace, Esc cancels and Ctrl+E exports. Finishing a scan opens Crop and rotate. Preview makes sense for film and high-resolution capture. On the recorded HP run, 150 dpi preview plus 300 dpi scanning took roughly 35 seconds versus 22 seconds for scanning directly.
- **Ask what is being scanned.** The user resolved the earlier debate in favor of asking. Kind gives size clues as well as a quality suggestion. Include Detect it for me. Card pairing, rounded corners, receipt-width snapping and book or passport dewarping need image-processing work. General photo multi-crop already exists. The approved examples are listed in §6a.
- **Measure first.** A Document purpose forcing A4 fails for a 14 × 21 cm French invoice book. Display the measured dimensions directly. “Same as the paper” describes a default before scanning. A4 and Letter are optional output frames. A richer picker could support regional sizes, search, mm/in custom sizes, pinning and per-kind defaults. The current [size table](../../../shinscan/app/src/options.rs) has 25 sizes plus the unframed option and lacks the carnet and JIS B3/B6.
- **Compare all adjustments.** Single with Original and the `\` shortcut, a draggable Split, and Side by side belong with zoom in the page view. Remember the preferred mode. Clicks on the page remain available to editing tools.
- **Outstanding layout decisions.** The selected design direction does not settle every discrepancy between the board and the written specification. Panel placement, bottom thumbnails, page-size order, group headings, the status area and the exact mix of simple and advanced controls still need design judgment.

### 12 December · Evaluation and corrections

The initial handoff reported the earlier tab fix, the film and glass captures, the unrun tests and the header scale discrepancy. A follow-up question asked for the exact location of every approved design. Section 6a now links each file individually. The follow-up evaluation verified the test results, inspected both themes, measured the selected text weight and exposed the page, source and keyboard issues.

The user also clarified that both physical inputs were loaded, the ADF would need manual reloading after one pass and ShinScan is being designed for its first users. The proposed Flatbed / ADF terminology is recorded in §1. The user asked to stop at evaluation, so no rename or visual change has been applied.

The user later described waiting several seconds at launch and watching parts of the interface move as the app loaded. [The startup evaluation](#startup-delay-and-layout-shifts) reproduced the change in two window sizes. A stable layout from the first frame and a shorter wait for the scanner are separate goals.

The user then authorized tests with real documents. A single flatbed scan was enough to check the first action after discovery and the transition to the live view. The ADF stack remains available for a feeder-specific test.

## 8. Proposed priorities

These are recommendations for a future implementation session. They are ordered by the effect on a person scanning and editing a document.

| Order | Work | Evidence of success |
|---|---|---|
| 1 | Stabilize [startup](#startup-delay-and-layout-shifts) and the [first scan](#first-real-flatbed-scan). | Keep controls and progress in place. Contain the help text at both sizes. Verify that opening files works during discovery. [Replay startup](#replay-startup) and compare the synthetic live state on each change. |
| 2 | Separate the next scan, selected page and per-kind defaults. Restore every page setting on selection. | Duplicate a Normal page, set its copy to Strong, alternate pages and edit another setting. Both pages retain their own values. Selecting Film leaves the paper page’s tools and dpi intact. A 14 × 21 cm page keeps its size unless deliberately reframed. |
| 3 | Use Flatbed and ADF consistently. Drive behavior from the source type. | Changing the visible wording cannot change which settings appear, whether preview is allowed or which source receives the scan request. The ADF description expands the acronym. |
| 4 | Correct readability and keyboard access. | Selected Scan and switch text meet the project’s 4.5:1 target in both themes. Keys activate the intended tab, focus stays visible and every Pages action fits at Larger. |
| 5 | Improve the two adjustment panels together. | Give the heading and subtitle clear hierarchy, align switches to the right, separate sections and compare the result at Normal and Larger. Test 340 px width and 28 px insets from P1d. The earlier review proposed trying 24 px as well. Check narrow widths, wrapping and scrolling. |
| 6 | Make the checks cover the risks above. | Derive the expected default height from the documented scale or set it to 36.8 for this fixture. Document scaled and fixed values in the spec and tokens. Add page switching, source switching, keyboard, contrast and track alignment checks, then compare captures after each change. |
| 7 | Evaluate larger feature work separately. | Define precise crop and rotation, speck review, scan-kind guidance, page comparison and export scope against the relevant boards. Resolve the layout decisions before moving entire panels. |

For a future switch-row implementation, [Rune’s compact switch](../../../third_party/rune/crates/rune-kit/src/controls/switch.rs) draws its own label using `small` and `text_faint`. One option is an app-side row with a semibold `text_base` label, flexible space and a named `Switch::new(…).label(…).hide_label()`. Keep one accessible control and make the entire row operable. [`SettingsPanel::set`](../../../shinscan/crates/shinscan-settings/src/lib.rs) records a change through `write`. The [app’s polling loop](../../../shinscan/app/src/main.rs) reads changed page options and schedules a render. Check the interaction against the selected page before judging the new screenshot.

**Original stopping point.** At the end of evaluation the 36 px assertion still failed. The user subsequently authorized UI changes. See the [implementation and current results](#what-changed-after-evaluation) for the updated baseline.

## Stable workspace bar, Scan stays blue, Export works (2026-12-12, later)

- **Tabs moved on click.** The selected tab used a heavier font than the others, so it got 0.6–1 px wider and the centred bar shifted everything. Now every tab keeps one weight, padding and border width. The spec and tokens say so.
- **Scan looked like the other tabs when not selected.** It now keeps its blue tint and light-blue text and icon, as `header-d.md` §5 already said.
- **Export (and Open files) failed** with "file dialogs need Rune's native-file-dialog feature". The feature is now on in `shinscan/Cargo.toml`.
- The [header comparison](#updated-screenshots) shows both states. The four workspace PNGs in [after-stable/](after-stable/) match the dark captures in [after/dark/](after/dark/) byte for byte.

<details>
<summary>Second set of workspace screenshots and layout trees</summary>

| Scan | Crop and rotate |
|---|---|
| [![Scan](after-stable/1-scan.png)](after-stable/1-scan.png) [Tree](after-stable/1-scan.tree.json) | [![Crop and rotate](after-stable/2-crop-and-rotate.png)](after-stable/2-crop-and-rotate.png) [Tree](after-stable/2-crop-and-rotate.tree.json) |
| **Clean up** | **Light and color** |
| [![Clean up](after-stable/3-clean-up.png)](after-stable/3-clean-up.png) [Tree](after-stable/3-clean-up.tree.json) | [![Light and color](after-stable/4-light-and-color.png)](after-stable/4-light-and-color.png) [Tree](after-stable/4-light-and-color.tree.json) |

</details>
