#!/usr/bin/env python3
"""Compare encoder revisions with identical allocators that always return the exact size."""

import argparse
from itertools import zip_longest
from pathlib import Path
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ("Cargo.toml", "src", "examples", "tests")


def stage(destination, revision):
    destination.mkdir()
    if revision is None:
        for name in SOURCE:
            source = ROOT / name
            if source.is_dir():
                shutil.copytree(source, destination / name)
            else:
                shutil.copy2(source, destination / name)
        if (ROOT / "Cargo.lock").is_file():
            shutil.copy2(ROOT / "Cargo.lock", destination / "Cargo.lock")
    else:
        revision = subprocess.check_output(
            ["git", "rev-parse", "--verify", "--end-of-options", f"{revision}^{{commit}}"],
            cwd=ROOT, text=True,
        ).strip()
        archive = subprocess.check_output(
            ["git", "archive", revision, *SOURCE], cwd=ROOT,
        )
        subprocess.run(["tar", "-xf", "-"], cwd=destination, input=archive, check=True)
    shutil.copy2(ROOT / "research/alloc_equivalence.rs", destination / "examples/alloc_equivalence.rs")
    # Declare the probe: a revision that declares any example gets no inferred ones.
    with open(destination / "Cargo.toml", "a") as manifest:
        manifest.write('\n[[example]]\nname = "alloc_equivalence"\npath = "examples/alloc_equivalence.rs"\n')
    return revision or "working tree"


def run_probe(source, target, args, locked=True):
    cargo = ["cargo", "run", "--quiet", "--example", "alloc_equivalence",
             "--target-dir", str(target)]
    if locked:
        cargo.append("--locked")
    if args.offline:
        cargo.append("--offline")
    if args.release:
        cargo.append("--release")
    run = subprocess.run(
        [*cargo, "--", args.case], cwd=source, check=True, stdout=subprocess.PIPE, text=True,
    )
    rows = {}
    for line in run.stdout.splitlines():
        name, outcome, encoded, trace = line.split("\t")
        if name in rows:
            raise ValueError(f"duplicate case: {name}")
        rows[name] = (outcome, bytes.fromhex(encoded), trace)
    return rows


def first_trace_difference(before, after):
    for worker, (old, new) in enumerate(zip(before.split("|"), after.split("|"))):
        for index, (left, right) in enumerate(zip_longest(old.split(","), new.split(","))):
            if left != right:
                return f"worker {worker} event {index}: {left or '(none)'} -> {right or '(none)'}"
    return "allocator count differs"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="origin/master")
    parser.add_argument("--candidate", help="Git revision to compare (default: working tree)")
    parser.add_argument("--release", action="store_true", help="build with Cargo's release profile")
    parser.add_argument("--offline", action="store_true", help="use cached Cargo dependencies")
    parser.add_argument("--alloc-trace", action="store_true", help="also require equal allocator call traces")
    parser.add_argument("--case", default="", help="run only case names containing this string")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="brotli-alloc-equivalence-") as tmp:
        tmp = Path(tmp)
        base, candidate = tmp / "base", tmp / "candidate"
        base_revision = stage(base, args.base)
        candidate_revision = stage(candidate, args.candidate)
        lock = candidate / "Cargo.lock"
        if not lock.exists():
            subprocess.run(
                ["cargo", "generate-lockfile", *(["--offline"] if args.offline else [])],
                cwd=candidate, check=True,
            )
        shutil.copy2(lock, base / "Cargo.lock")
        print(f"Comparing {base_revision} -> {candidate_revision}", flush=True)
        # The base may declare fewer dependencies than the candidate's lock file, such as a
        # dev-dependency added later. Let Cargo drop those entries; the rest stay pinned.
        old_rows = run_probe(base, base / "target", args, locked=False)
        new_rows = run_probe(candidate, candidate / "target", args)

    if not old_rows or old_rows.keys() != new_rows.keys():
        parser.error("the two runs must produce the same nonempty set of cases")

    differences = 0
    for name, (old_status, old_bytes, old_trace) in old_rows.items():
        new_status, new_bytes, new_trace = new_rows[name]
        changes = []
        if old_status != new_status:
            changes.append(f"outcome {old_status!r} -> {new_status!r}")
        elif old_status != "ok":
            changes.append(f"both runs failed: {old_status}")
        if old_bytes != new_bytes:
            index = next((i for i, (a, b) in enumerate(zip(old_bytes, new_bytes)) if a != b),
                         min(len(old_bytes), len(new_bytes)))
            changes.append(f"compressed bytes differ at offset {index} ({len(old_bytes)} -> {len(new_bytes)} bytes)")
        if args.alloc_trace and old_trace != new_trace:
            changes.append(first_trace_difference(old_trace, new_trace))
        if changes:
            differences += 1
            print(f"{name}: {', '.join(changes)}")

    print(f"{len(old_rows) - differences}/{len(old_rows)} cases matched and round-tripped")
    return int(differences != 0)


if __name__ == "__main__":
    raise SystemExit(main())
