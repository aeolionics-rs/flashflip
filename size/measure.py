# SPDX-FileCopyrightText: 2026 Aeolionics, LLC
#
# SPDX-License-Identifier: MIT OR Apache-2.0

"""Builds size/ for thumbv6m at opt-level "z" and prints the code its entry points link, in all.

Compiler builtins are left out: a firmware links them anyway. Fails over the budget. Run from the
repository root: python3 -I size/measure.py
"""

import pathlib
import subprocess
import sys

# What the code measured after the log and settings, with some room; the target is 2 KB (PLAN.md, open question 3).
BUDGET = 8192
HERE = pathlib.Path(__file__).resolve().parent


def tool(name):
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=HERE, check=True, capture_output=True, text=True).stdout.strip()
    found = list(pathlib.Path(sysroot).glob(f"lib/rustlib/*/bin/{name}"))
    if not found:
        sys.exit(f"{name} not found: rustup component add llvm-tools")
    return str(found[0])


def main():
    # Built in the workspace's target directory, out of the way of the sources.
    target = HERE.parent / "target" / "size"
    subprocess.run(["cargo", "build", "--release", "--target", "thumbv6m-none-eabi", "--target-dir", str(target)], cwd=HERE, check=True)
    lib = target / "thumbv6m-none-eabi/release/libflashflip_size.a"
    out = subprocess.run([tool("llvm-nm"), "--size-sort", "-S", "--defined-only", str(lib)], check=True, capture_output=True, text=True).stdout
    total = 0
    obj = ""
    for line in out.splitlines():
        if line.endswith(":"):
            obj = line
            continue
        parts = line.split()
        if len(parts) == 4 and "compiler_builtins" not in obj and parts[2] in "TtRr" and not parts[3].startswith("__"):
            total += int(parts[1], 16)
    print(f"flashflip on thumbv6m, opt-level z: {total} bytes of code and read-only data (budget {BUDGET})")
    if total > BUDGET:
        sys.exit(f"over budget by {total - BUDGET} bytes")


if __name__ == "__main__":
    main()
