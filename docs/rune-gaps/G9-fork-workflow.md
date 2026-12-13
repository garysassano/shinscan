# G9: Fork maintenance cost — workflow and dry run

Status: **done** (2026-12-10/11). There's a workflow, a helper script (`spikes/tools/rune_fork.py`) and a full dry run: our one fork change (G10) was rebased onto 411 newer upstream commits, then ShinScan and the rune-viewer spike were built against the result. Everything happened in scratch. `third_party/rune` and the private fork weren't touched, and nothing was pushed.

## 1. Where things stand

- **Superproject:** `SCAN-LAB` is the git repo `dysasm/shinscan` (private).
- **Submodule `third_party/rune`:** points at the private fork `dysasm/shinscan-rune`, branch `shinscan`:
  - `97a719d` "rune upstream dev at afd6ec0 (snapshot …)": a root commit with no parent. Its tree is **byte-identical to upstream `afd6ec0`** (verified: both trees are `ab4dd658`).
  - `95b2035`: G10 (rune-kit slider look and sheen switch). This is our only patch.
- **The local clone is shallow** (one commit). GitHub refused it as a push, which is why the fork starts from a snapshot instead of real upstream history.
- **Remotes in `third_party/rune`:**
  - `origin` = anomalyco/rune. Upstream, but its push URL is still live.
  - `fork` = dysasm/shinscan-rune.

## 2. Upstream velocity (measured)

| Window | Upstream commits | What it meant for us |
|---|---|---|
| afd6ec0 → +90 min | 30 (+48k / −2.4k lines) | Nothing that touched our APIs |
| afd6ec0 → +17 h (`3fbc2fd0`, 2026-12-11 04:57 +10:00) | **411** | rune-kit split into `rune-kit-core` (#5485); slider code refactored (#5376); rune's `[patch.crates-io]` list dropped 4 accesskit crates; 1 "Breaking" changelog note |
| Nov 1 → Dec 10 | ~3,880 (≈97/day, peaks of ~300/day) | Single main author (Luke Parker 2,887; Kit Langton 689; a bot 164) |

Upstream records breaking changes as `changelog/unreleased/*.md` notes with "**Breaking** … **Migration:** …". There are 25 of them in the tree today. The kit split wasn't flagged as one, because `rune-kit` re-exports `rune-kit-core` and so doesn't break apps. It only breaks *forks*. So the changelog alone isn't enough: `rune_fork.py status` also lists the files we patch that upstream moved.

## 3. The workflow

### 3.1 Repos, remotes, branches
In `third_party/rune`:
- **Remotes:**
  - Rename `origin` to `upstream` and disable pushing to it: `git remote set-url --push upstream DISABLED`. Upstream takes no PRs; this makes an accidental push impossible.
  - `fork` stays as it is (dysasm/shinscan-rune).
- **`shinscan`:** our patches as a linear series, one topic per commit, on top of exactly one upstream commit. Each commit message ends with these trailers:
  ```
  ShinScan-Gap: G10
  Upstream-Issue: anomalyco/rune#NNNN   (once filed)
  ```
- **Tag `shinscan/base`:** the upstream commit the series sits on. `rune_fork.py status` reads it.
- **Tag `shinscan/<YYYY-MM-DD>`:** each accepted upgrade's tip, pushed to `fork`.
  - This matters because **the superproject records submodule commits**, and an upgrade rewrites `shinscan`.
  - Without a tag, the old tips become unreachable on GitHub, and older ShinScan commits can't check out their rune any more.
  - So every tip that was ever committed in the superproject gets a tag before it's rewritten.
- `git config rerere.enabled true`: conflict resolutions are recorded once and replayed at the next rebase.

### 3.2 Leaving the snapshot (first upgrade only)
- The snapshot root has no shared history with upstream. The dry run shows that doesn't matter for rebasing:
  ```
  git rebase --onto <upstream-rev> 97a719d shinscan
  ```
  This replays our patches onto real upstream history. Afterwards `shinscan` has true upstream ancestry, and `merge-base`, `range-diff` and `status` work without hints.
- **Pushing that branch needs the full upstream history**, because GitHub won't take a push from a shallow clone. So before the first push run:
  ```
  git fetch --unshallow upstream
  ```
  Measured in the dry run: **37 s, and the pack grows from 115 to 266 MiB** (5,682 commits back to 2026-10-22). That's cheap, so take the full history.
- Alternative if the full history is unwanted: keep a snapshot chain, one squashed "upstream at X" commit per upgrade, each the parent of the next. It works, but you lose upstream `log`/`blame` inside the fork. It's not recommended unless the history proves too big.

### 3.3 Carrying patches: rebase, not a patch queue
- A rebased branch with `rerere` and `range-diff` gives everything a quilt/stgit queue would. It also keeps each change as a clean commit that an upstream issue can point to.
- Merging upstream into `shinscan` is rejected: it buries our patches in merge commits.
- Patches to rune's **vendored crates** follow upstream's own convention: change `vendor/<crate>` and `vendor/<crate>.patch` together, so `scripts/vendor-*.sh` can rebuild them.
- After each accepted upgrade, `git format-patch shinscan/base..shinscan` gives a readable copy of the series (as in `docs/rune-gaps/G9/`).

### 3.4 Keeping `[patch.crates-io]` in sync
- Apps keep **path dependencies** into `third_party/rune`. The rev is then automatically the checked-out one, vendored crates included.
- What can drift is the **list** of patched crates. It just did: upstream stopped patching `accesskit_{windows,atspi_common,unix,macos}`, and every app failed with "patch location … does not contain packages matching `accesskit_atspi_common`".
- `python spikes/tools/rune_fork.py patch-sync` rewrites the block in every app manifest that builds rune, using rune's root `Cargo.toml`. It finds those manifests itself (8 today: `shinscan/` and 7 spikes); `--check` changes nothing and fails if any block is stale.
- Tested two ways:
  - on the scratch copies: stale → rewritten → clean build;
  - on the real repo: all 8 are in sync with the current pin, and nothing was written.
- If apps ever move to `git = …, rev = …` dependencies, use upstream's own `scripts/check_rune_pins.py` instead.

### 3.5 Upgrade procedure and gates
Work in a separate worktree of `third_party/rune` and a copy of the apps (or a branch of the superproject), with their own `CARGO_TARGET_DIR`. Use `-j 6`, one build at a time.
1. `git fetch upstream dev`, then `python spikes/tools/rune_fork.py status`. It shows:
   - how many commits we're behind and our patch list;
   - files both sides changed, and files we patch that upstream moved or deleted;
   - "Breaking" notes and commits;
   - changes to the patch list.
2. `git tag shinscan/<date-of-old-tip> shinscan`, then `git rebase --onto upstream/dev shinscan/base shinscan`. Resolve conflicts, then review `git range-diff`.
3. `python spikes/tools/rune_fork.py patch-sync`.
4. **Build gate:** `cargo build -j 6` for the `shinscan` workspace (required) and `spikes/rune-viewer` (the GPU-compositor reference). Other spikes are allowed to rot; build them only when their gap is reopened.
5. **Test gate:** `python spikes/tools/rune_fork.py tests`. It runs the `rune-kit-core` and `rune-kit` lib tests and fails only on failures that aren't in `docs/rune-gaps/G9/known-test-failures.txt`.
   - Upstream's own Windows failures drift: 5 at afd6ec0, 22 at 3fbc2fd0. So when NEW failures appear, run the same command on pristine upstream (`git checkout --detach upstream/dev`; it's an incremental rebuild) before blaming our patches, then refresh the baseline from that run.
   - Plus each of our patches' own tests, e.g. `cargo test -p rune-kit --test integration slider_look`.
6. **Look gate:** `SHINSCAN_DEMO=1 shinscan --snap new.png` from a debug build (or `--features dev-tools`), compared by eye with the previous one. G10's shadcn sliders are the thing most likely to regress.
7. Commit in the superproject: the submodule pointer, the synced manifests and `Cargo.lock`. Move `shinscan/base`, push the branch with `--force-with-lease` plus the tags to `fork`, and push the superproject. Pushing is the user's step, or an agent's with the user's explicit go-ahead.
8. Record the upgrade in DESIGN §11: old → new rev, commits taken, conflicts, time spent.

### 3.6 Fork improvement → upstream issue
- When a fork patch is proven (measured before and after in its `docs/rune-gaps/<ID>-*.md`), the user files an issue on anomalyco/rune:
  - the problem and our numbers;
  - the patch;
  - whether it rebases cleanly.
- **The fork is private**, so a link to `dysasm/shinscan-rune` won't open for upstream. Either attach the patch (`git format-patch -1 <commit>`) or a public gist, or make `shinscan-rune` public on its own (it holds only rune plus our patches; the app repo stays private). That's the user's call.
- Record the issue number in the commit's `Upstream-Issue:` trailer.
- When upstream ships its own version, `range-diff` shows our commit emptying or conflicting at the next rebase. Drop ours then, and move the app to upstream's API.
- Agents never file issues.

## 4. Dry run (2026-12-11)

All work was in `C:\Users\Gary\AppData\Local\Temp\claude\s\503528216617\scratchpad\g9\`.
- `fork/`: a clone of `third_party/rune`, with upstream fetched (`--shallow-since=2026-12-09`, push disabled).
- `third_party/rune/`: a worktree on `dryrun/shinscan`.
- `shinscan/` and `spikes/{rune-viewer,scan-core}`: copies of the apps, laid out so their relative paths resolve the same way.
- Build output went to `target-apps/` and `target-rune/`.

**Result: 411 commits behind. One patch had to be ported by hand (~15 min). One build breakage hit every app: the stale `[patch.crates-io]` list, fixed by `patch-sync`. App source code needed no change.**

| Step | What happened | Effort |
|---|---|---|
| `status` | Flagged exactly the trouble: all 5 rune-kit files G10 touches were moved into `rune-kit-core`; `lib.rs` conflicts; patch list −4 accesskit crates; 1 breaking note (Runtime fields, not used by us) | seconds |
| Rebase of G10 | git's rename detection carried `radio.rs`, `metrics.rs`, the new `metrics/slider.rs` and the tests over by itself. Hand work: `slider.rs`/`range_slider.rs` (upstream deleted and rewrote them in `rune-kit-core`, with a shared `slider_track` and `SliderChrome`), `actions.rs` (Contrast/Submit now go through a `solid()` helper, so the sheen switch moved into it: 1 line), exports moved from `rune-kit/lib.rs` (now a facade) to `rune-kit-core/lib.rs`. Result: +272/−25 instead of +276/−34. The ported patch is `docs/rune-gaps/G9/G10-ported-to-3fbc2fd0.patch` | ~15 min |
| `cargo check -p rune-kit-core -p rune-kit` | Clean | 1 min 46 s |
| App build, before `patch-sync` | **Both apps failed**: "patch location … does not contain packages matching `accesskit_atspi_common`" | — |
| `patch-sync` | Rewrote both blocks (9 → 5 entries) | seconds |
| App build, after `patch-sync` | **Both apps build with no source changes.** `shinscan` workspace (app + 5 crates) and `spikes/rune-viewer`, debug, `-j 6`. No new warnings in our code, no deprecations | cargo reported 2 min 41 s + 2 min 36 s |
| Tests | `rune_fork.py tests`: rune-kit-core + rune-kit lib tests, 998 passed and 22 failed. **The same 22 fail on pristine upstream `3fbc2fd0`** (upstream's Windows failures, up from 5 at afd6ec0), so G10 adds none. G10's own `slider_look` integration tests: 4/4 pass | ~10 min (mostly compiling) |
| Look gate | `SHINSCAN_DEMO=1 shinscan --snap`: G10's sliders render as in `docs/ui/g10-shadcn-sliders.png`. That's a white range, zinc-800 track and ringed thumb; checked by pixel sampling: range (250,250,250), track (39,39,42). Flat buttons too. The whole window draws normally | 1 min |

**Total hands-on effort for this upgrade: ~30 min.** That's the patch port, one `patch-sync`, and reading the status output. Machine time on top: ~20 min of builds and tests at `-j 6`.

API changes the spike and app use, read from the diff:
- `compose` (Compositor, Frame, DeviceKey) and `effect`: unchanged.
- rune-kit Table, Select, NumberField and Menubar: moved into `rune-kit-core` but re-exported unchanged. NumberField was internally re-composed (#5376).
- `Runtime` fields `env`, `viewport` and others became `pub(crate)`. Our code already uses `f.rt.env()`.

## 5. Recommended cadence

- **Upgrade weekly**, and also right before starting any new fork patch, so new patches are written against fresh code.
- In 17 hours upstream moved every file our one patch touches and changed the patch list. After a month (~3,000 commits) the port would be a rewrite, not a rebase. A week (~700 commits) keeps each upgrade to an hour or less while we carry a handful of patches.
- **One session owns each upgrade.** Never upgrade while gap or feature sessions are building against the pin. Announce the new pin in DESIGN §6 and §11.
- **Keep the series short:** prefer app-side crates (as G4–G6 did) over fork patches. File upstream issues early, so patches can be dropped. Each patch carried costs roughly 15 min per upgrade when upstream refactors the area under it.

## 6. Files
- `spikes/tools/rune_fork.py`: `status`, `patch-sync [--check]` and `tests` (Python 3.11+, no dependencies; never fetches or pushes).
- `docs/rune-gaps/G9/known-test-failures.txt`: the test baseline the `tests` gate compares against.
- `docs/rune-gaps/G9/G10-ported-to-3fbc2fd0.patch`: G10 rebased onto upstream `3fbc2fd0`, ready for the real upgrade.

## 7. For the main session (not done here)
1. Rename `origin` to `upstream` and disable its push URL.
2. Tag `shinscan/2026-12-10` at `95b2035` and push the tag.
3. `git fetch --unshallow upstream`.
4. Run the first real upgrade with the procedure in §3.5, reusing the ported G10 patch.
5. Decide whether `shinscan-rune` becomes public (for upstream issues).
6. Update the G9 row and DESIGN §6/§11.
