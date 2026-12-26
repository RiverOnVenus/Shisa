#!/usr/bin/env bash
# Checks that need no root, desktop session, or network: shell syntax,
# workflow and packaging YAML, XML and SVG and polkit policy syntax, desktop
# entries, systemd unit syntax, and local documentation links.
#
# The systemd check validates a copy whose ExecStart points at /bin/true,
# because a fresh checkout and a CI runner do not have the installed binaries.
# The package checks own the real executable paths.
set -euo pipefail

here=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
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
done < <(git -C "$root" ls-files '*.sh' ':(glob)**/PKGBUILD' '*.install')

# ShellCheck adds semantic checks beyond the parser. The sudo redirects in
# the live scripts are intentionally the invoking user's and carry a disable.
if command -v shellcheck >/dev/null 2>&1; then
    while IFS= read -r file; do
        run "$file: shellcheck" shellcheck --severity=warning "$root/$file"
    done < <(git -C "$root" ls-files '*.sh' ':(glob)**/PKGBUILD' '*.install')
else
    checked=$((checked + 1))
    fail "shellcheck is missing (install shellcheck)"
fi

# YAML, including GitHub workflows and the package manifest.
while IFS= read -r file; do
    run "$file: YAML" python3 - "$root/$file" <<'PY'
import sys
import yaml

with open(sys.argv[1], "rb") as handle:
    yaml.safe_load(handle)
PY
done < <(git -C "$root" ls-files '*.yml' '*.yaml')

# GitHub Actions semantics, including the shell in run blocks when shellcheck
# is on PATH. The YAML check above only proves the files parse.
if command -v actionlint >/dev/null 2>&1; then
    checked=$((checked + 1))
    if ! (cd "$root" && actionlint -no-color); then
        fail "GitHub workflows: actionlint"
    fi
else
    checked=$((checked + 1))
    fail "actionlint is missing (install actionlint)"
fi

# XML, SVG, and polkit policy files. --nonet keeps a DTD from reaching out.
if command -v xmllint >/dev/null 2>&1; then
    while IFS= read -r file; do
        run "$file: XML" xmllint --nonet --noout "$root/$file"
    done < <(git -C "$root" ls-files '*.xml' '*.svg' '*.policy' 'data/io.github.RiverOnVenus.Shisa.conf')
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

run "Dolphin folder menu" python3 - "$root/data/shisa-folder.servicemenu" <<'PY'
from configparser import ConfigParser
import sys

menu = ConfigParser(interpolation=None)
menu.optionxform = str
menu.read(sys.argv[1], encoding="utf-8")
entry = menu["Desktop Entry"]
assert entry["Type"] == "Service"
assert entry["MimeType"] == "inode/directory;"
assert entry["X-KDE-RequiredNumberOfUrls"] == "1"
assert entry["X-KDE-Protocol"] == "file"
actions = entry["Actions"].rstrip(";").split(";")
assert actions == ["_SEPARATOR_", "lock", "unlock", "unprotect"]
separator = menu["Desktop Action _SEPARATOR_"]
assert separator["Icon"] == "io.github.RiverOnVenus.Shisa"
for action in actions[1:]:
    item = menu[f"Desktop Action {action}"]
    assert item["Exec"] == f"shisa folder --notify {action} %f"
    assert item["Name"] and item["Name[zh_CN]"]
    assert "Icon" not in item
PY

# Systemd unit syntax. systemd-analyze reports a malformed line as a warning
# and still exits 0, so output that names the unit under test is a failure.
# The host's own units can also emit warnings while dependencies are loaded,
# and those are not this check's concern.
check_unit() {
    local file=$1
    local base
    base=$(basename -- "$file")
    sed -E 's@^(ExecStart|ExecStopPost)=.*@\1=/bin/true@' "$root/$file" > "$tmp/$base"
    checked=$((checked + 1))
    local output
    if ! output=$(systemd-analyze verify --man=no "$tmp/$base" 2>&1); then
        printf '%s\n' "$output" >&2
        fail "$file: systemd unit"
        return
    fi
    if [[ $output == *"$tmp/$base"* ]]; then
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
# skipped, and so are URLs and absolute paths. A fragment is checked against
# the headings and explicit anchors of the target Markdown file.
run "Markdown local links and anchors" python3 - "$root" <<'PY'
import os
import re
import subprocess
import sys

root = sys.argv[1]
files = subprocess.check_output(
    ["git", "-C", root, "ls-files", "-z", "--cached", "--others",
     "--exclude-standard", "*.md"], text=True
).split("\0")
files = sorted({file for file in files if os.path.isfile(os.path.join(root, file))})
inline = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
html_href = re.compile(r'href="([^"]+)"')
html_src = re.compile(r'src="([^"]+)"')
heading = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
explicit_anchor = re.compile(r'<a\s+(?:name|id)="([^"]+)"')


def slug(text):
    text = re.sub(r"`([^`]*)`", r"\1", text)
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = text.strip().lower()
    text = re.sub(r"[^\w\- ]", "", text, flags=re.UNICODE)
    return text.replace(" ", "-")


def anchors_for(path):
    seen = {}
    found = set()
    in_fence = False
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            stripped = line.lstrip()
            if stripped.startswith("```") or stripped.startswith("~~~"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            match = heading.match(line)
            if match:
                base = slug(match.group(2))
                count = seen.get(base, 0)
                seen[base] = count + 1
                found.add(base if count == 0 else f"{base}-{count}")
            found.update(explicit_anchor.findall(line))
    return found


anchors = {
    relative: anchors_for(os.path.join(root, relative)) for relative in files
}
missing = 0
checked = 0
anchors_checked = 0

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
            targets = [(target, True) for target in inline.findall(line)]
            targets += [(target, True) for target in html_href.findall(line)]
            targets += [(target, False) for target in html_src.findall(line)]
            for target, check_anchor in targets:
                target = target.strip()
                if target.startswith("<") and target.endswith(">"):
                    target = target[1:-1]
                target = target.split()[0] if target.split() else ""
                path_part, _, fragment = target.partition("#")
                if not path_part and not fragment:
                    continue
                if path_part.startswith(
                    ("http://", "https://", "mailto:", "ftp:", "/")
                ):
                    continue
                checked += 1
                if path_part:
                    resolved = os.path.normpath(os.path.join(base, path_part))
                else:
                    resolved = path
                if not os.path.exists(resolved):
                    print(
                        f"{relative}: missing link target {path_part or target}",
                        file=sys.stderr,
                    )
                    missing += 1
                    continue
                if not check_anchor or not fragment:
                    continue
                if not resolved.endswith(".md") or not os.path.isfile(resolved):
                    continue
                target_relative = os.path.relpath(resolved, root)
                anchors_checked += 1
                if fragment not in anchors.get(target_relative, set()):
                    print(
                        f"{relative}: missing anchor #{fragment} in {target_relative}",
                        file=sys.stderr,
                    )
                    missing += 1

if missing:
    print(
        f"meta: {checked} local links and {anchors_checked} anchors checked, {missing} missing",
        file=sys.stderr,
    )
    sys.exit(1)
print(f"meta: {checked} local links and {anchors_checked} anchors resolve")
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
