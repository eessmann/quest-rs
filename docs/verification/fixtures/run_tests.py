#!/usr/bin/env python3
"""Run every fixture test below this directory.

Each file runs in its own process, because several directories hold modules
with the same name (`run`, `test_run`).
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import subprocess
import sys

FIXTURES = Path(__file__).resolve().parent
PATTERNS = ("test_*.py", "*_test.py")


def run(path):
    # unittest exits with status 5 when a file holds no tests (Python 3.12 and later).
    return subprocess.run(
        [sys.executable, "-B", "-m", "unittest", "discover", "-s", path.parent, "-p", path.name],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )


def main():
    files = sorted({path for pattern in PATTERNS for path in FIXTURES.rglob(pattern)})
    if not files:
        sys.exit(f"no fixture tests found below {FIXTURES}")
    failed = []
    with ThreadPoolExecutor(min(4, os.cpu_count() or 1)) as pool:
        for path, result in zip(files, pool.map(run, files)):
            name = path.relative_to(FIXTURES)
            print(f"== {name}\n{result.stdout}", flush=True)
            if result.returncode:
                failed.append(f"{name} (exit status {result.returncode})")
    if failed:
        sys.exit("\n".join([f"{len(failed)} of {len(files)} fixture test files failed:", *failed]))
    print(f"all {len(files)} fixture test files passed")


if __name__ == "__main__":
    main()
