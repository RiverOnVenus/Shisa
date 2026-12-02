#!/usr/bin/env bash
# Checks that need no root, desktop session, or network: shell syntax,
# workflow and packaging YAML, XML and SVG and polkit policy syntax, desktop
# entries, systemd unit syntax, and local documentation links.
#
# The systemd check validates a copy whose ExecStart points at /bin/true,
# because a fresh checkout and a CI runner do not have the installed binaries.
# The package checks own the real executable paths.
set -euo pipefail

here=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname -- "$here")
tmp=$(mktemp -d "${TMPDIR:-/tmp}/shisa-meta.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

failures=0
checked=0

fail() {
    printf 'meta: %s\n' "$*" >&2
    failures=$((failures + 1))
}

run() {
    local description=$1
    shift
    checked=$((checked + 1))
    if ! "$@"; then
        fail "$description"
    fi
}

# Shell syntax. PKGBUILD and the pacman install script are bash too.
while IFS= read -r file; do
    run "$file: bash syntax" bash -n "$root/$file"
done < <(git -C "$root" ls-files '*.sh' 'PKGBUILD' '*.install')

# YAML, including GitHub workflows and the package manifest.
while IFS= read -r file; do
    run "$file: YAML" python3 - "$root/$file" <<'PY'
import sys
import yaml

with open(sys.argv[1], "rb") as handle:
    yaml.safe_load(handle)
PY
done < <(git -C "$root" ls-files '*.yml' '*.yaml')

# XML, SVG, and polkit policy files. --nonet keeps a DTD from reaching out.
if command -v xmllint >/dev/null 2>&1; then
    while IFS= read -r file; do
        run "$file: XML" xmllint --nonet --noout "$root/$file"
    done < <(git -C "$root" ls-files '*.xml' '*.svg' '*.policy')
else
    checked=$((checked + 1))
    fail "xmllint is missing (install libxml2 or libxml2-utils)"
fi

# Desktop entries.
if command -v desktop-file-validate >/dev/null 2>&1; then
    while IFS= read -r file; do
        run "$file: desktop entry" desktop-file-validate "$root/$file"
    done < <(git -C "$root" ls-files '*.desktop')
else
    checked=$((checked + 1))
    fail "desktop-file-validate is missing (install desktop-file-utils)"
fi

# Systemd unit syntax. systemd-analyze reports a malformed line as a warning
# and still exits 0, so output that names the unit under test is a failure.
# The host's own units can also emit warnings while dependencies are loaded,
# and those are not this check's concern.
check_unit() {
    local file=$1
    local base
    base=$(basename -- "$file")
    sed -E 's|^ExecStart=.*|ExecStart=/bin/true|' "$root/$file" > "$tmp/$base"
    checked=$((checked + 1))
    local output
    if ! output=$(systemd-analyze verify --man=no "$tmp/$base" 2>&1); then
        printf '%s\n' "$output" >&2
        fail "$file: systemd unit"
        return
    fi
    if printf '%s\n' "$output" | grep -Fq -- "$tmp/$base"; then
        printf '%s\n' "$output" >&2
        fail "$file: systemd unit warning"
    fi
}

if command -v systemd-analyze >/dev/null 2>&1; then
    while IFS= read -r file; do
        check_unit "$file"
    done < <(git -C "$root" ls-files '*.service')
else
    checked=$((checked + 1))
    fail "systemd-analyze is missing (install systemd)"
fi

# Local links in Markdown and inline HTML. Fenced code and inline code are
# skipped, and so are URLs, anchors, and absolute paths.
run "Markdown local links" python3 - "$root" <<'PY'
import os
import re
import subprocess
import sys

root = sys.argv[1]
files = subprocess.check_output(
    ["git", "-C", root, "ls-files", "*.md"], text=True
).splitlines()
inline = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
html = re.compile(r'(?:src|href)="([^"]+)"')
missing = 0
checked = 0

for relative in files:
    path = os.path.join(root, relative)
    base = os.path.dirname(path)
    in_fence = False
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            stripped = line.lstrip()
            if stripped.startswith("```") or stripped.startswith("~~~"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            line = re.sub(r"`[^`]*`", "", line)
            for target in inline.findall(line) + html.findall(line):
                target = target.strip()
                if target.startswith("<") and target.endswith(">"):
                    target = target[1:-1]
                target = target.split()[0] if target.split() else ""
                target = target.split("#", 1)[0]
                if not target or target.startswith(
                    ("http://", "https://", "mailto:", "ftp:", "/", "#")
                ):
                    continue
                checked += 1
                resolved = os.path.normpath(os.path.join(base, target))
                if not os.path.exists(resolved):
                    print(
                        f"{relative}: missing link target {target}",
                        file=sys.stderr,
                    )
                    missing += 1

if missing:
    print(
        f"meta: {checked} local links checked, {missing} missing",
        file=sys.stderr,
    )
    sys.exit(1)
print(f"meta: {checked} local links resolve")
PY

if [ "$failures" -ne 0 ]; then
    passed=$((checked - failures))
    if [ "$failures" -eq 1 ]; then
        printf 'meta: 1 check failed, %d passed\n' "$passed" >&2
    else
        printf 'meta: %d checks failed, %d passed\n' "$failures" "$passed" >&2
    fi
    exit 1
fi
printf 'meta: %d checks passed\n' "$checked"
