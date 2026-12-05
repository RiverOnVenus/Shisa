#!/usr/bin/env bash
set -euo pipefail

here=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd "$here/.."

python3 - <<'PY'
import csv
import json
from pathlib import Path
import re
import subprocess

listing = subprocess.check_output(
    ["cargo", "test", "--workspace", "--tests", "--locked", "--", "--list"], text=True
)
registered = set(re.findall(r"^(?:\w+::)*(\w+): test$", listing, re.MULTILINE))
seen = set()

with Path("tests/coverage.tsv").open(encoding="utf-8") as catalog:
    rows = csv.reader(catalog, delimiter="\t")
    if next(rows, None) != ["id", "kind", "target"]:
        raise SystemExit("coverage: expected id, kind and target columns")
    for identifier, kind, target in rows:
        if not re.fullmatch(r"(?:LG|TK|IN|AS|LK|WA|PL|BP)-\d+", identifier):
            raise SystemExit(f"coverage: invalid ID {identifier!r}")
        if identifier in seen:
            raise SystemExit(f"coverage: duplicate ID {identifier}")
        seen.add(identifier)

        if kind == "rust":
            names = set(target.split())
            missing = names - registered
            if not names or missing:
                raise SystemExit(f"coverage: {identifier}: unregistered Rust tests {sorted(missing)}")
        elif kind in {"js", "source", "manual", "retired"}:
            file, separator, detail = target.partition(":")
            if kind in {"manual", "retired"}:
                marker = identifier
            elif not separator or not detail:
                raise SystemExit(f"coverage: {identifier}: missing source marker")
            elif kind == "js":
                marker = f"test({json.dumps(detail, ensure_ascii=False)}"
            else:
                marker = detail
            path = Path(file)
            if not path.is_file() or marker not in path.read_text(encoding="utf-8"):
                raise SystemExit(f"coverage: {identifier}: {marker!r} missing from {file!r}")
        else:
            raise SystemExit(f"coverage: {identifier}: unknown kind {kind!r}")

if not seen:
    raise SystemExit("coverage: no check rows found")
print(f"coverage: {len(seen)} rows resolve")
PY
