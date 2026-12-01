import argparse
import os
import subprocess
import sys
from itertools import count
from pathlib import Path


def sweep_up(trial, worker, expected):
    phase = f"{worker}-up"
    trial(phase, 0, 0)
    for value in count(1):
        even, odd = (value, 0) if worker == "even" else (0, value)
        marker = trial(phase, even, odd)
        if not marker:
            return value - 1
        if marker != expected:
            raise RuntimeError(f"expected {expected} in {phase}, got {marker}")


def main():
    parser = argparse.ArgumentParser(
        description="Find each worker's allocation count, then race both down to zero."
    )
    parser.add_argument("file", type=Path, help="file to compress on each trial")
    name = "oom_check_sweep.exe" if os.name == "nt" else "oom_check_sweep"
    default_binary = Path(__file__).resolve().parents[1] / "target" / "release" / "examples" / name
    parser.add_argument(
        "--binary", type=Path, default=default_binary, help="path to the built oom_check_sweep example"
    )
    args = parser.parse_args()
    binary = args.binary.resolve()

    def trial(phase, even, odd):
        result = subprocess.run(
            [str(binary), "--count-only", str(args.file), str(even), str(odd)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        marker = result.stderr.strip()
        if result.returncode or marker not in ("", "even thread", "odd thread"):
            raise RuntimeError(f"oom_check_sweep {even} {odd} exited {result.returncode}: {marker}")
        print(f"{phase}\t{even}\t{odd}\t{marker or '-'}", flush=True)
        return marker

    print("phase\teven\todd\twinner", flush=True)
    even = sweep_up(trial, "even", "even thread")
    odd = sweep_up(trial, "odd", "odd thread")
    print(f"Allocations measured: even {even}, odd {odd}", file=sys.stderr)

    for step in range(max(even, odd) + 1):
        trial("down", max(0, even - step), max(0, odd - step))


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError) as error:
        sys.exit(str(error))
