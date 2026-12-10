# G9: Fork maintenance cost — workflow and dry run

Status: **partial** (usage limit hit mid-task, 2026-12-10). The workflow and the upstream measurements are done. The spike build against the new rev has **not** produced a verified result, and the helper script is not written yet. See "Left to do".

## 1. Upstream velocity (measured 2026-12-10)

- Our pin `afd6ec0` (2026-12-10 12:01 +10:00). Upstream `dev` at fetch time: `b00a90a` (13:33 the same day).
- **30 commits behind after ~90 minutes**: 340 files, +48,215 / −2,418 lines, all linear (0 merges).
- Over 2026-11-01 → 2026-12-10: ~3,880 commits, **~97 commits/day** on average, peaks of 267–306/day. 2,887 of them by one author (Luke Parker), then Kit Langton (689) and a bot (164).
- Of the 30 new commits, the areas touched were `crates/rune` (184 files), `rune-media` (46), `rune-kit` (14), `vendor/winit` (4), `vendor/wgpu-hal` (3).
- **The `[patch.crates-io]` key set did not change** (same 9 vendored crates). Their *contents* did change (winit, wgpu-hal). With path patches that's automatic (see §3).
- One breaking change landed in that window: #5277 made 7 `Runtime` fields `pub(crate)` (`env`, `viewport`, `time_scale`, `reduced_motion`, `transparent`, `scene`, `wall_start`). Our spike already uses `f.rt.env()` and only the still-public `state`, `text`, `instances`, so by reading the code it shouldn't break.
- `crates/rune/src/compose*` (Compositor, Frame, DeviceKey, `effect`) and rune-kit's Table/Select/NumberField/Menubar files are **untouched** in this range. rune-kit changes are additive (media_viewer, DiffView hooks).
- **Upstream documents breaking changes:** every PR adds `changelog/unreleased/<date>-<slug>.md` (1,052 files), and 25 of them contain "**Breaking** … **Migration:** …". That makes them the cheapest upgrade signal to grep.
- Upstream already ships `scripts/check_rune_pins.py`. It checks an app's git-pinned rune deps and patch list against rune's root `Cargo.toml`. It's useful if we ever switch apps to git deps (§3).
- Note: `third_party/rune` is a **shallow clone (depth 1)**. Fine for building; for a fork, deepen it (`git fetch --shallow-since=<date>`), or rebasing and range-diff get awkward.

## 2. Proposed workflow

**Where the fork lives:** turn `third_party/rune` itself into the fork repo (it's already a git checkout), with these remotes:
- `upstream` = `https://github.com/anomalyco/rune.git`, with its push URL set to `DISABLED`;
- optionally `origin` = the user's own GitHub fork. **This is a proposal; nothing was pushed.** Pushing gives a URL to link from upstream issues, plus a backup.

**Branches and tags:**
- `scanlab/main`: our patches as a linear series of small commits on top of one upstream commit (the "base"). One topic per commit. Each commit gets trailers `Scanlab-Gap: G1` and, once filed, `Upstream-Issue: anomalyco/rune#NNNN`.
- `scanlab/base`: a lightweight tag (or branch) at the upstream commit we're on.
- A tag `scanlab/YYYY-MM-DD` on each accepted upgrade, so apps and docs can name the exact fork rev.

**Carrying the patches: rebase the branch, not a quilt/stgit queue.**
- Enable `git config rerere.enabled true` so repeated conflict resolutions are replayed.
- After each rebase, `git range-diff old-base..old-tip new-base..new-tip` shows exactly how each of our patches changed.
- Export `git format-patch scanlab/base..scanlab/main -o docs/rune-gaps/G9/patches/` at each tag, as a readable record outside the repo.
- Merging upstream into our branch is rejected: it buries our patches, so they can't be linked cleanly from issues.
- Patches to vendored crates follow upstream's own convention: edit `vendor/<crate>` and its `vendor/<crate>.patch` together, so `scripts/vendor-*.sh` still reproduces them.

**Keeping `[patch.crates-io]` in sync in app workspaces:**
- Keep apps on **path deps** into `third_party/rune` (as the spikes do now). Then "same rev" holds automatically: the app always builds whatever is checked out, vendored crates included.
- The only drift is the **key set**: rune adding or dropping a vendored crate. A helper script (not written yet, see Left to do) should regenerate the app's block from rune's root `Cargo.toml`, rewriting the paths relative to the app, and offer a `--check` mode for gating.
- If we ever move apps to `git = <our fork>, rev = …`, use upstream's `scripts/check_rune_pins.py` instead.

**Upgrade gates**, in order, stopping at the first failure. Each runs in a worktree of the candidate, with its own `CARGO_TARGET_DIR`:
1. `git rebase` with no unresolved conflicts, and the range-diff reviewed.
2. Read the new `changelog/unreleased/*` files that contain "Breaking", and apply their migrations.
3. Patch-block key check: the key set is unchanged, or the app blocks are regenerated.
4. `cargo check` / `cargo build --release` of every app and spike that uses rune (`spikes/rune-viewer`, `spikes/rune-g1`, later `scan-app`).
5. rune's own tests for the crates we touch: `cargo test -p rune -p rune-kit` (plus a crate we patch).
6. Headless smoke: `rune-viewer --snap out.png` and `--tree`, compared with the previous tag's output.
7. Optional, manual: one restored-window run via `spikes/tools/run_top.ps1`. No timed benchmarks are needed to gate.

**Fork improvement → upstream issue:**
- When a `Scanlab-Gap` commit is proven (measured before/after in its `docs/rune-gaps/<ID>-*.md`), write an issue with:
  - the problem and our measurement;
  - a link to the commit on the user's GitHub fork (or an attached patch, if it isn't pushed);
  - a note on whether the change rebases cleanly.
- Record the issue number in the commit's trailer.
- When upstream lands its own fix, drop our commit at the next rebase (range-diff shows it emptying).
- Filing is always done by the user, never by an agent.

## 3. Recommended cadence

- At ~100 commits/day, following every commit is pointless, and waiting months is dangerous: breaking notes pile up, ~25 in the open changelog right now.
- **Recommend: upgrade weekly while the fork is small** (pick the latest `dev` commit that passes the gates), plus an ad-hoc upgrade when upstream lands something we want.
- **Never upgrade in the middle of a gap investigation.** Every session must agree on one pin. The main session owns the bump and updates DESIGN §6.

## 4. Dry run

Everything happened in scratch, outside the repo: `C:\Users\Gary\AppData\Local\Temp\claude\s\503528216617\scratchpad\g9\`. `third_party/rune` was not touched; nothing was pushed.
- `rune-fork/`: a clone of `third_party/rune` with remote `upstream` (push disabled) and branch `scanlab/main` at `afd6ec0`.
- `third_party/rune/`: a worktree at `upstream/dev` (`b00a90a`), on branch `dryrun/upstream`.
- `spikes/{rune-viewer,scan-core}`: copies, so the relative `../../third_party/rune` paths point at the worktree.
- A release build with `CARGO_TARGET_DIR=…/g9/target-new` ran for 1 min 19 s:
  - It re-resolved the lockfile against the new rev. That added symphonia, spellbook, sctk-adwaita, tiny-skia 0.11 and others, so new default-feature dependencies arrived (relevant to G2).
  - My log filter hid the compiler output. **No exe was produced and the result is unverified.** Re-run without the filter to get the breakage list.
- **Rebase effort today: zero.** `scanlab/main` has no patches yet, so the rebase is a fast-forward.
- Expected app breakage, from reading the diff: none in the APIs the spike uses. **This must be confirmed by the build.**

## 5. Left to do

1. Re-run the build of the copied spike at `b00a90a` with full output, and list the errors (or confirm a clean build).
2. Write `spikes/tools/rune_fork.py`:
   - `patch-sync [--check]`: regenerate or check the app patch blocks from rune's `Cargo.toml`;
   - `status`: commits behind, new "Breaking" changelog notes, patch-key diff, touched files under the APIs we import.
3. Once the user agrees: deepen `third_party/rune`, add the `upstream` remote and `scanlab/main`, and decide whether to push to their GitHub.
