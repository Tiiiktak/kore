#!/usr/bin/env python3
"""Generate or check TypeScript wire contracts from `src/kore/contracts/schema.py`."""
from __future__ import annotations

import argparse
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))

from kore.contracts.schema import render_typescript_contracts  # noqa: E402

OUT_PATH = os.path.join(
    ROOT, "src", "kore", "workbench", "web", "src", "lib", "contracts.generated.ts"
)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true", help="Exit non-zero if TS contracts are stale")
    args = ap.parse_args()

    rendered = render_typescript_contracts()
    if args.check:
        try:
            current = open(OUT_PATH, encoding="utf-8").read()
        except OSError:
            print(f"contracts: missing {OUT_PATH}", file=sys.stderr)
            return 1
        if current != rendered:
            print(f"contracts: {OUT_PATH} is out of date; run python3 scripts/gen_contracts.py", file=sys.stderr)
            return 1
        print("contracts: up to date")
        return 0

    os.makedirs(os.path.dirname(OUT_PATH), exist_ok=True)
    with open(OUT_PATH, "w", encoding="utf-8") as f:
        f.write(rendered)
    print(f"contracts: wrote {OUT_PATH}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
