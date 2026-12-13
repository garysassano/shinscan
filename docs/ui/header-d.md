# ShinScan header D: specification

**Current implementation, 12 December.** [Watch the new native header](ui-test-2026-12-12/motion/flow.mp4) or see [the change log and screenshots](ui-test-2026-12-12/README.md#one-moving-workspace-highlight). Four transparent tabs share a single indicator in a rounded track. Export sits 12 points outside the track. Only the indicator moves, with separate 230 and 280 ms spring parameters for the two edges. Reduced motion moves it immediately. Hover changes label and icon colour. The old tint, dividers and individual pill fills are gone.

The specification, tokens, HTML prototype and screenshot below document the earlier header D design.

Companion files, all in `docs/ui/`:

| File | What it is |
|---|---|
| `header-d.md` | This spec: layout, sizes, colours, states, behaviour, accessibility |
| `header-d.tokens.json` | The same values as design tokens ([W3C DTCG format](https://design-tokens.github.io/community-group/format/)) |
| `header-d.html` | A standalone, working reference in plain HTML/CSS/JS (open it in any browser) |
| `header-d.png` | Screenshot of the real app |
| `artifact-screens/` | Screenshots of every board of the design canvas, including each P1d workspace (see its README) |

Implementation in the app: `shinscan/app/src/ui.rs` (`top_bar`, `WORKSPACES`), workspaces in `shinscan/app/src/panels.rs` (`recipe_panel`).

---

## 1. Purpose

The top bar of ShinScan. It switches between the app's **workspaces** and shows that:

- **Scan** is where pages come **in**;
- **Crop and rotate · Clean up · Light and color** are what is done to pages **afterwards** (adjustments, revisited at any time, in any order);
- **Export** is how pages go **out**.

The work is **not a fixed sequence**: users add, remove and export pages, then scan more. So the bar must not look like a wizard or a pipeline (no numbered steps, no arrows between the parts).

## 2. Anatomy

```
┌──────────────────────────────────────────────────────────────────────────────────────────────┐
│ [logo] ShinScan        ╭──────────────────────────────────────────────────────────╮       [⚙] │
│                        │ (⎙ Scan) │ Crop and rotate  Clean up  Light and color │ (Export ⇪) │      │
│                        ╰──────────────────────────────────────────────────────────╯           │
└──────────────────────────────────────────────────────────────────────────────────────────────┘
  left zone (grows)              centre: the workspace bar                   right zone (grows)
```

| # | Part | Kind | Content |
|---|---|---|---|
| 1 | Logo | image, 26 × 26 | the app icon (`shinscan/app/assets/logo-64.png`) |
| 2 | App name | text | "ShinScan" |
| 3 | Workspace bar | container, `role=tablist` | holds 4–8 |
| 4 | Scan | pill tab, blue | scanner icon + "Scan" |
| 5 | Divider | 1 px line | decorative |
| 6 | Adjust tabs | 3 text tabs | "Crop and rotate", "Clean up", "Light and color" |
| 7 | Divider | 1 px line | decorative |
| 8 | Export | pill button, white | "Export" + export icon (trailing) |
| 9 | Settings | icon button | gear; opens the settings popover |

## 3. Layout

- **Bar row:** full width, height **56 px**, horizontal padding **14 px**, items centred vertically, background `bg.base`.
- **Three zones:** left zone and right zone each have `width: 0; flex-grow: 1`, so the workspace bar stays **exactly centred** in the window whatever the side contents are. The left zone holds logo + name (gap 10 px). The right zone is right-aligned and holds Settings.
- **Workspace bar:** padding **4 px**, gap **2 px** between children, corner radius **20 px** (fully round), fill `bg.deep`, border **1 px** `border.muted`.
- **Dividers:** 1 × 18 px, `border.muted`, horizontal margin 6 px.
- **Scan pill:** height **32 px**, padding left 12 / right 14 px, icon–label gap 7 px, radius **16 px**.
- **Adjust tabs:** standard kit buttons (height 32 px), radius **16 px**, horizontal padding about 14 px.
- **Export:** standard kit button (height 32 px), radius **16 px**, icon after the label.
- Minimum window width for the bar to fit without overlap: about **1000 px**. Below that, see §9.

## 4. Typography

- Font: **Inter** (system UI fallback). The app uses the kit's `body_medium` style for the name, Scan and the tab labels.
- Size **14 px**, weight **500** for every tab, selected or not (2026-12-12): a heavier selected label is wider, and the centred bar would move on every click. Selection shows by fill and text color only. Padding and border width also stay the same in every state (an unselected tab keeps a transparent 1 px border).
- Labels in sentence case, no ellipsis, never wrap.

## 5. Colour (dark theme)

Values are the dark theme of the prototypes; the app uses the kit tokens named in brackets, which also have light-theme values.

| Use | Dark value | Kit token |
|---|---|---|
| Top bar background | `#0b0b0c` | `bg_base` |
| Workspace bar fill | `#121214` | `bg_deep` |
| Workspace bar border, dividers | `#232327` / `#2a2a2e` | `border_muted` |
| Accent (Scan) | `#3b82f6` | `border_focus` |
| Scan, not selected: fill | accent at 16 % opacity, see-through (`#192438` on the bar) | `border_focus.alpha(0.16)` |
| Scan, not selected: text and icon | `#bfdbfe` (accent mixed 55 % toward text) | `border_focus.mix(text_base, 0.55)` |
| Scan, selected fill and text | `#2563eb` / `#ffffff` | Same as all selected workspaces |
| Tab, not selected: text | `#a1a1aa` | `GhostMuted` button |
| Tab, selected fill and text | `#2563eb` / `#ffffff` | Hover fill `#1d4ed8` |
| Export: fill / text | `#fafafa` / `#09090b` | `Contrast` button |
| Name text | `#fafafa` | `text_base` |
| Focus ring | `#3b82f6`, 2 px, offset 2 px | `border_focus` |

Colour never carries meaning alone: Scan and Export also differ from the tabs by **shape** (pill with icon) and **position** (the two ends of the bar).

## 6. States

| Element | Default | Hover | Selected / active | Disabled | Busy |
|---|---|---|---|---|---|
| Scan | blue tint 16 %, light-blue text | tint 26 % | solid blue, white label and icon | — | Always reads “Scan”. Progress appears in the status bar. |
| Adjust tab | muted text, no fill | kit ghost hover | solid blue, white text (same weight), `aria-selected=true` | — | — |
| Export | white | kit hover | ring `0 0 0 2px bar, 0 0 0 4px accent` (prototype only) | **50 % opacity** when the document has no pages (still focusable) | — |

Exactly one of Scan / the three tabs is selected at any time. Export is an action, never "selected" in the app.

## 7. Behaviour

| Action | Result |
|---|---|
| Click **Scan** | Shows the Scan workspace: scanner picker, capture settings (source, colour mode, dpi, bit depth, feeder), and **Scan page / Preview / Open files** pinned at the bottom of the right panel. It does **not** start a scan. |
| Click a **tab** | Shows that workspace in the right panel. The page view, the page list and the tool rail stay as they are. |
| Click **Export** | Opens the save dialog (one PDF of all pages, or a TIFF/PNG per page). |
| **Ctrl+Enter** | Scans the next page from **any** workspace. |
| **Ctrl+E** | Export. |
| **Esc** while scanning | Cancels the scan. |
| Scan finishes | The app opens **Crop and rotate** so the new page can be checked. |
| Hover **Scan** | Tooltip with the next scan's summary, e.g. "Next scan: Flatbed · 300 dpi · Colour. Ctrl+Enter scans from any workspace". |

The selected workspace is app state (`State::panel_tab`: 0 Scan, 1 Crop and rotate, 2 Clean up, 3 Light and color).

### What each workspace holds

| Workspace | Contents |
|---|---|
| Scan | scanner, purpose, source, colour mode, resolution, bit depth, split-items-on-glass, feeder options, size and time estimate |
| Crop and rotate | page size (As is / A4 / Letter / other), turn upright, crop to the item, centre, straighten |
| Clean up | whiter paper, remove specks, strength, remove stains; descreen, grain and noise, sharpen |
| Light and color | histogram, levels, colour, tone, curve, film (negative), redactions |

Rule behind the split: **if changing it doesn't need the scanner to run again, it is not a Scan setting.**

## 8. Accessibility

- The row is `role=toolbar`, label "Workspaces". The bar is `role=tablist`; Scan and the three adjust tabs are `role=tab` with `aria-selected`; Export is a `button`.
- Every control is keyboard-focusable and shows the 2 px focus ring. Tab order: logo (not focusable) → Scan → tabs → Export → Settings.
- Icon-only controls are avoided in the bar (user feedback: icons alone are harder to recognise and hit). Settings is the one icon button and has a label and tooltip.
- Text contrast (WCAG 2, dark theme): muted tab `#a1a1aa` on `#121214` 7.3 : 1; Scan `#bfdbfe` on `#192438` 10.9 : 1; selected workspace white on `#2563eb` 5.2 : 1, Export `#09090b` on `#fafafa` 19.1 : 1.
- The logo has the text alternative "ShinScan logo"; the dividers are hidden from assistive tech.

## 9. Responsive (not built yet)

Proposed when the window is narrower than about 1000 px, in this order:
1. hide the app name (keep the logo);
2. shorten "Crop and rotate" to "Crop", "Light and color" to "Light";
3. below about 760 px, the three tabs become icon + label stacked (rail style), never icon-only.

## 10. Decisions and rejected options

- **Chosen (user, 2026-12-11):** D, "very elegant". Scan and Export are in the same bar as the tabs.
- **Rejected:** Scan and Export at opposite window edges (felt distant); Scan and Export together in a far corner (C: "in a completely different place"); icon-only Scan and Export (hard to click); a pipeline of arrow steps (B: implies a fixed workflow); a "Before / after" button in the top bar (comparing lives in the page view's own bar: Single / Split / Side by side).
- **Names:** "Crop and rotate · Clean up · Light and color", US spelling. Alternatives if they change: Retouch / Repair for Clean up, Tone / Adjust for Light and color.
- **Selection update, 12 December.** Earlier boards used a tinted Scan pill and a grey adjustment tab. The selected workspace was hard to identify. All four now use the same strong blue for selection. Inactive Scan retains its translucent tint.
- **Logo:** temporary, generated (fal nano-banana): navy rounded square, white page, glowing blue scan line.

Full history: `docs/DESIGN.md` §11, entries of 2026-12-11. Interactive prototypes: the Claude artifact "ShinScan redesign alternatives" (boards P1 and P1d), owner-only.
