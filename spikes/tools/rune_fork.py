#!/usr/bin/env python3
"""Maintain ShinScan's rune fork (third_party/rune). See docs/rune-gaps/G9-fork-workflow.md.

    python spikes/tools/rune_fork.py status [--to upstream/dev] [--base REV]
    python spikes/tools/rune_fork.py patch-sync [--check] [MANIFEST ...]
    python spikes/tools/rune_fork.py tests [--jobs 6] [--known FILE]

status      What an upgrade to --to would bring: commits behind, upstream's "Breaking" changelog
            notes and commit subjects, files both our patches and upstream touched (conflict risk),
            and changes to rune's [patch.crates-io] list. It reads only; run
            `git -C third_party/rune fetch upstream dev` first.
patch-sync  Rewrites the [patch.crates-io] block of every app manifest that builds rune (found
            automatically, or the ones given) from rune's root Cargo.toml, with paths relative to
            each app. --check changes nothing and exits 1 if any block is out of date.
tests       Runs rune-kit-core and rune-kit lib tests and compares the failures with the known
            baseline (docs/rune-gaps/G9/known-test-failures.txt). Exits 1 only on NEW failures.

Python 3.11+, no dependencies. Never fetches or pushes anything by itself.
"""
import argparse
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RUNE = ROOT / "third_party" / "rune"
KNOWN = ROOT / "docs" / "rune-gaps" / "G9" / "known-test-failures.txt"
SKIP_DIRS = {"target", "third_party", ".git", "VueScan", "VueScan2", "node_modules"}


def git(*args, rune=None):
    return subprocess.run(["git", "-C", str(rune or RUNE), *args], check=True, capture_output=True, text=True, encoding="utf-8").stdout


def rev_ok(rev, rune=None):
    return subprocess.run(["git", "-C", str(rune or RUNE), "rev-parse", "--verify", "-q", rev + "^{commit}"], capture_output=True).returncode == 0


def rune_patch(rev=None, rune=None):
    """rune's [patch.crates-io] table, from the working tree or from `rev`."""
    text = git("show", f"{rev}:Cargo.toml", rune=rune) if rev else ((rune or RUNE) / "Cargo.toml").read_text(encoding="utf-8")
    return tomllib.loads(text).get("patch", {}).get("crates-io", {})


# ---------------------------------------------------------------- status

def find_base(rune, to):
    """The upstream commit our patches sit on: tag shinscan/base, else the merge base with `to`."""
    if rev_ok("refs/tags/shinscan/base", rune):
        return git("rev-parse", "shinscan/base", rune=rune).strip()
    try:
        return git("merge-base", "HEAD", to, rune=rune).strip()
    except subprocess.CalledProcessError:
        sys.exit("No shared history with upstream (the fork starts from a snapshot commit). Pass --base "
                 "<snapshot-root> or tag the upstream commit it equals as shinscan/base after fetching it.")


def cmd_status(a):
    rune = Path(a.rune)
    to = a.to
    if not rev_ok(to, rune):
        sys.exit(f"{to} not found: run `git -C {rune} fetch upstream dev` first")
    base = a.base or find_base(rune, to)
    ours = git("log", "--format=%h %s", f"{base}..HEAD", rune=rune).splitlines()
    # When the base is a snapshot (no shared history), compare upstream from the upstream commit
    # whose tree equals it.
    up_base = a.upstream_base or base
    if not rev_ok(up_base, rune) or subprocess.run(["git", "-C", str(rune), "merge-base", "--is-ancestor", up_base, to]).returncode != 0:
        sys.exit(f"{up_base} is not an ancestor of {to}; pass --upstream-base <upstream rev the fork started from>")
    behind = git("rev-list", "--count", f"{up_base}..{to}", rune=rune).strip()
    print(f"base {git('log', '-1', '--format=%h %ci', up_base, rune=rune).strip()}  ->  {to} {git('log', '-1', '--format=%h %ci', to, rune=rune).strip()}")
    print(f"upstream commits to take: {behind}")
    print(f"our patches on top of base: {len(ours)}")
    for line in ours:
        print(f"  {line}")

    ours_files = set(git("diff", "--name-only", base, "HEAD", rune=rune).split())
    up_files = set(git("diff", "--name-only", up_base, to, rune=rune).split())
    gone = sorted(f for f in ours_files if file_at(up_base, f, rune) and not file_at(to, f, rune))
    clash = sorted(f for f in ours_files & up_files if f not in gone)
    print(f"\nfiles both sides changed (likely conflicts): {len(clash)}")
    for f in clash:
        print(f"  {f}")
    if gone:
        print("files we patch that upstream moved or deleted (port by hand):")
        for f in gone:
            print(f"  {f}")

    print("\nupstream breaking changes:")
    added = git("diff", "--name-only", "--diff-filter=A", up_base, to, "--", "changelog", rune=rune).split()
    n = 0
    for f in added:
        body = git("show", f"{to}:{f}", rune=rune)
        if re.search(r"\*\*Breaking", body):
            n += 1
            first = body.strip().splitlines()[0]
            print(f"  {f}\n    {first[:300]}{'…' if len(first) > 300 else ''}")
    for line in git("log", "--format=%h %s", f"{up_base}..{to}", rune=rune).splitlines():
        if re.search(r"!:|BREAKING|\bbreaking\b", line):
            n += 1
            print(f"  commit {line}")
    if n == 0:
        print("  none found")

    old, new = rune_patch(up_base, rune), rune_patch(to, rune)
    if old.keys() != new.keys():
        print(f"\n[patch.crates-io] list changes: +{sorted(new.keys() - old.keys())} -{sorted(old.keys() - new.keys())}")
        print("  after upgrading, run: python spikes/tools/rune_fork.py patch-sync")
    else:
        print(f"\n[patch.crates-io] list unchanged ({len(new)} crates)")


def file_at(rev, path, rune):
    return subprocess.run(["git", "-C", str(rune), "cat-file", "-e", f"{rev}:{path}"], capture_output=True).returncode == 0


# ---------------------------------------------------------------- patch-sync

def app_manifests():
    out = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and not d.startswith(".")]
        if "Cargo.toml" in filenames:
            p = Path(dirpath) / "Cargo.toml"
            text = p.read_text(encoding="utf-8")
            if re.search(r"^\[patch\.crates-io\]", text, re.M) and "third_party/rune/vendor" in text:
                out.append(p)
    return sorted(out)


def render_entry(name, spec, app_dir):
    if isinstance(spec, dict) and "path" in spec:
        spec = dict(spec)
        spec["path"] = Path(os.path.relpath(RUNE / spec["path"], app_dir)).as_posix()
    if not isinstance(spec, dict):
        return f'{name} = "{spec}"'
    parts = []
    for k, v in spec.items():
        if isinstance(v, bool):
            parts.append(f"{k} = {str(v).lower()}")
        elif isinstance(v, list):
            parts.append(f"{k} = [" + ", ".join(f'"{x}"' for x in v) + "]")
        else:
            parts.append(f'{k} = "{v}"')
    return f"{name} = {{ {', '.join(parts)} }}"


def synced(text, app_dir, patch):
    """`text` with its [patch.crates-io] section rebuilt: rune's entries first, then the app's own."""
    lines = text.splitlines(keepends=True)
    start = next(i for i, l in enumerate(lines) if l.strip() == "[patch.crates-io]")
    end = next((i for i in range(start + 1, len(lines)) if lines[i].lstrip().startswith("[")), len(lines))
    # Keep the app's own entries: keys rune doesn't patch and that don't point into rune/vendor.
    own = [l for l in lines[start + 1:end]
           if l.strip() and not l.lstrip().startswith("#")
           and l.split("=")[0].strip() not in patch and "third_party/rune/vendor" not in l]
    trailing = [l for l in lines[start + 1:end] if not l.strip()]
    body = [render_entry(k, v, app_dir) + "\n" for k, v in patch.items()] + own
    if end < len(lines):
        body.append("\n" if not trailing else trailing[-1])
    return "".join(lines[:start + 1] + body + lines[end:])


def cmd_patch_sync(a):
    patch = rune_patch()
    manifests = [Path(m).resolve() for m in a.manifests] or app_manifests()
    stale = 0
    for m in manifests:
        old = m.read_text(encoding="utf-8")
        new = synced(old, m.parent, patch)
        rel = m.relative_to(ROOT).as_posix() if m.is_relative_to(ROOT) else m.as_posix()
        if new == old:
            print(f"ok     {rel}")
            continue
        stale += 1
        if a.check:
            print(f"STALE  {rel}")
        else:
            m.write_text(new, encoding="utf-8", newline="")
            print(f"wrote  {rel}")
    if a.check and stale:
        sys.exit(1)


# ---------------------------------------------------------------- tests

def cmd_tests(a):
    env = dict(os.environ)
    if a.target_dir:
        env["CARGO_TARGET_DIR"] = a.target_dir
    cmd = ["cargo", "test", "-j", str(a.jobs), "-p", "rune-kit-core", "-p", "rune-kit", "--lib", "--no-fail-fast"]
    print("$", " ".join(cmd), f"(in {a.rune})")
    p = subprocess.run(cmd, cwd=a.rune, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace")
    out = p.stdout + p.stderr
    failed = sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", out, re.M)))
    summary = re.findall(r"^test result: .*$", out, re.M)
    for s in summary:
        print(s)
    if p.returncode != 0 and not failed:
        print(out[-4000:])
        sys.exit("tests did not run (build error?)")
    known = set()
    if Path(a.known).exists():
        known = {l.split("#")[0].strip() for l in Path(a.known).read_text(encoding="utf-8").splitlines()} - {""}
    new = [t for t in failed if t not in known]
    fixed = sorted(known - set(failed))
    print(f"failed: {len(failed)}  known: {len(set(failed) & known)}  NEW: {len(new)}")
    for t in new:
        print(f"  NEW  {t}")
    for t in fixed:
        print(f"  no longer failing (drop from baseline): {t}")
    sys.exit(1 if new else 0)


def main():
    global RUNE
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap =argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--rune", default=str(RUNE), help="rune checkout (default third_party/rune)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("status")
    s.add_argument("--to", default="upstream/dev")
    s.add_argument("--base", help="where our patches start (default: tag shinscan/base, else merge-base)")
    s.add_argument("--upstream-base", help="upstream commit equal to --base when --base is a snapshot commit")
    s.set_defaults(fn=cmd_status)
    s = sub.add_parser("patch-sync")
    s.add_argument("--check", action="store_true")
    s.add_argument("manifests", nargs="*")
    s.set_defaults(fn=cmd_patch_sync)
    s = sub.add_parser("tests")
    s.add_argument("--jobs", type=int, default=6)
    s.add_argument("--known", default=str(KNOWN))
    s.add_argument("--target-dir")
    s.set_defaults(fn=cmd_tests)
    a = ap.parse_args()
    RUNE = Path(a.rune).resolve()
    a.fn(a)


if __name__ == "__main__":
    main()
