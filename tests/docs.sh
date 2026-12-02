#!/usr/bin/env bash
# Every test name in the invariant catalog and the defect register must still
# have a definition.
#
# Both documents map a documented rule to a table test or a generated check.
# Those names are prose, not links, so a rename or deletion would otherwise
# leave the document pointing at nothing. This checks symbol existence, not
# that the test still exercises the rule.
set -euo pipefail

here=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname -- "$here")
missing=0
checked=0

# Print the names in the Check column of table rows matching the pattern, then
# verify each has a `fn` definition under the given source roots.
check_names() {
    local doc=$1
    local pattern=$2
    shift 2
    if [ ! -f "$doc" ]; then
        echo "${doc#"$root"/}: missing" >&2
        return 1
    fi
    local -a names
    mapfile -t names < <(
        awk -F'|' "$pattern"'{ print $4 }' "$doc" \
            | grep -o '`[^`]*`' \
            | tr -d '`' \
            | sed 's/.*:://' \
            | grep -E '^[a-z][a-z0-9_]+$' \
            | sort -u || true
    )
    if [ "${#names[@]}" -eq 0 ]; then
        echo "${doc#"$root"/}: no check names found" >&2
        return 1
    fi
    local name
    for name in "${names[@]}"; do
        if ! grep -rq "fn ${name}(" "$@"; then
            echo "${doc#"$root"/}: ${name} has no fn definition" >&2
            missing=$((missing + 1))
        fi
    done
    checked=$((checked + ${#names[@]}))
}

# The policy catalog is checked against shisad, the crate it describes.
check_names "$root/docs/invariants.md" '/^\| [A-Z]+-[0-9]+ /' \
    "$root/crates/shisad/src" "$root/crates/shisad/tests"

# The defect register spans the whole workspace.
check_names "$root/docs/bug-properties.md" '/^\| BP-[0-9]+ /' "$root/crates"

if [ "$missing" -ne 0 ]; then
    exit 1
fi

echo "docs: ${checked} check names resolve"
