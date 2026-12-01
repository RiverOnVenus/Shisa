#!/usr/bin/env bash
# Every test name in the invariant catalog must still have a definition.
#
# The catalog maps each policy invariant to a table test or a generated check.
# Those names are prose, not links, so a rename or deletion would otherwise
# leave docs/invariants.md pointing at nothing. This checks symbol existence,
# not that the test still exercises the invariant.
set -euo pipefail

here=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname -- "$here")
catalog="$root/docs/invariants.md"

if [ ! -f "$catalog" ]; then
    echo "docs/invariants.md: missing" >&2
    exit 1
fi

# The Check column is the fourth field of a table row: empty, id, invariant,
# check. Backticked names there are test names, optionally written as
# `file::name`. Code identifiers in the invariant column are not read.
mapfile -t names < <(
    awk -F'|' '/^\| [A-Z]+-[0-9]+ / { print $4 }' "$catalog" \
        | grep -o '`[^`]*`' \
        | tr -d '`' \
        | sed 's/.*:://' \
        | grep -E '^[a-z][a-z0-9_]+$' \
        | sort -u || true
)

if [ "${#names[@]}" -eq 0 ]; then
    echo "docs/invariants.md: no check names found" >&2
    exit 1
fi

missing=0
for name in "${names[@]}"; do
    if ! grep -rq "fn ${name}(" "$root/crates/shisad/src" "$root/crates/shisad/tests"; then
        echo "docs/invariants.md: ${name} has no fn definition" >&2
        missing=$((missing + 1))
    fi
done

if [ "$missing" -ne 0 ]; then
    exit 1
fi

echo "docs/invariants.md: ${#names[@]} check names resolve"
