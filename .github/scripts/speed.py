#!/usr/bin/env python3
"""How fast spit writes on this runner: each workload for 5 s on a 2 GiB file, one worker and then 64.

The table goes to the log and to the job's summary page. A run that fails fails the step; the speeds are
only reported. j64 with 4 MiB blocks runs at q4: q64 would need 16 GiB of buffers, past a runner's memory.
"""
import os
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPIT = ROOT / "rust" / "target" / "release" / ("spit.exe" if os.name == "nt" else "spit")
FILE = pathlib.Path(os.environ.get("RUNNER_TEMP", tempfile.gettempdir())) / "spit-speed.img"
# Each block size alone, then over 64 workers splitting the file.
PAIRS = [("ws1k4086", "ws1k4086j64q4"), ("ws1k4096", "ws1k4096j64q4"), ("ws1k4", "ws1k4j64")]


def run(workload):
    """MiB/s and IOPS, and the backend spit chose; None and spit's output when it fails."""
    out = subprocess.run(
        [str(SPIT), "-f", str(FILE), "-G", "2GiB", "-c", workload, "-t", "5"],
        capture_output=True,
        text=True,
    )
    summary = re.search(r"write_MiB_s=([\d.]+) IOPS=(\d+)", out.stdout)
    backend = re.search(r"backend=(\S+)", out.stdout + out.stderr)
    if out.returncode != 0 or not summary:
        return None, f"exit {out.returncode}\n{out.stdout}{out.stderr}"
    return (float(summary[1]), int(summary[2]), backend[1] if backend else "?"), None


def main():
    rows, failures, backend = [], [], "?"
    for alone, many in PAIRS:
        base = None
        for workload in (alone, many):
            result, why = run(workload)
            if result is None:
                failures.append(f"-c {workload}: {why}")
                rows.append(f"| `{workload}` | failed | | |")
                continue
            mib, iops, backend = result
            if workload == alone:
                base = mib
            ratio = f"{mib / base:.2f}x" if workload == many and base else ""
            rows.append(f"| `{workload}` | {mib:,.0f} | {iops:,} | {ratio} |")
    FILE.unlink(missing_ok=True)
    platform = f"{os.environ.get('RUNNER_OS', sys.platform)} {os.environ.get('RUNNER_ARCH', '')}".strip()
    table = "\n".join(
        [
            f"### spit write speed, {platform} (backend {backend})",
            "",
            "5 s each on a 2 GiB file in the runner's temp directory; j64 splits it 64 ways.",
            "",
            "| workload | MiB/s | IOPS | j64 / j1 |",
            "|---|--:|--:|--:|",
            *rows,
            "",
        ]
    )
    print(table)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write(table + "\n")
    for failure in failures:
        print(failure, file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
