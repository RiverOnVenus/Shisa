#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
helper=${1:-"$root/target/debug/shisa-folders"}
[[ $EUID -ne 0 ]] || { echo "Run as an unprivileged user" >&2; exit 1; }
[[ -x $helper ]] || { echo "Build shisa-folders first" >&2; exit 1; }
home=$(mktemp -d "${TMPDIR:-$HOME/.cache/agent-scratch}/shisa-folders.XXXXXXXX")
trap 'rm -rf -- "$home"' EXIT
mkdir -p "$home/Videos/Private" "$home/Other"
printf 'video data\n' > "$home/Videos/Private/sample"

unshare --map-auto --map-user=1000 --map-group=1000 --setuid=0 --setgid=0 \
    --mount --propagation private --fork -- \
    bwrap --clearenv --setenv PATH /usr/bin --die-with-parent \
    --unshare-pid --unshare-net --unshare-ipc --unshare-uts \
    --cap-add CAP_SYS_ADMIN --cap-add CAP_DAC_READ_SEARCH \
    --cap-add CAP_SETUID --cap-add CAP_SETGID --cap-add CAP_SETPCAP \
    --ro-bind /usr /usr --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --proc /proc --dev /dev --dir /run --dir /var/lib --dir /mnt --dir /home --chmod 0755 /home \
    --bind "$home" /home/test --ro-bind "$helper" /helper \
    --file 3 /etc/passwd --chdir / /usr/bin/bash -euo pipefail \
    3<<<'test:x:1000:1000::/home/test:/usr/bin/bash' <<'SANDBOX'
umask 077
mkdir /run/shisa-folders /var/lib/shisa-folders
mkdir /mnt/data
mount --bind /home/test/Other /mnt/data
helper=(setpriv --bounding-set=-all,+sys_admin,+dac_read_search --no-new-privs /helper)
user=(setpriv --reuid=1000 --regid=1000 --clear-groups)
socket=/run/shisa-folders/control
folder=/home/test/Videos/Private
data=/mnt/data/Private
moved='/home/test/Moved videos\040'
"${user[@]}" mkdir "$data"
printf 'data\n' | "${user[@]}" tee "$data/sample" >/dev/null

start() {
    "${helper[@]}" &
    pid=$!
    for attempt in {1..200}; do
        [[ -S $socket ]] && return
        sleep 0.01
    done
    return 1
}

stop() {
    kill "$pid"
    wait "$pid" || [[ $? -eq 143 ]]
    SERVICE_RESULT=success "${helper[@]}" --release
}

request() {
    local action=$1 path=${2:-$folder}
    result=$(printf '1000\t%s\t%s\n' "$action" "$path" | socat - "UNIX-CONNECT:$socket")
    [[ $result == ok ]] || { echo "$result" >&2; exit 1; }
}

reject() {
    local action=$1 path=$2
    result=$(printf '1000\t%s\t%s\n' "$action" "$path" | socat - "UNIX-CONNECT:$socket")
    [[ $result == error$'\t'* ]] || { echo "expected rejection: $result" >&2; exit 1; }
}

start
[[ $("${user[@]}" cat "$folder/sample") == "video data" ]]
request protect
request lock
mountpoint -q "$folder"
if "${user[@]}" cat "$folder/sample" 2>/dev/null; then exit 1; fi
request unlock
[[ $("${user[@]}" cat "$folder/sample") == "video data" ]]
request lock
"${user[@]}" mv /home/test/Videos "$moved"
stop
[[ $("${user[@]}" cat "$moved/Private/sample") == "video data" ]]
"${user[@]}" mv "$moved" /home/test/Videos
start
mountpoint -q "$folder"
"${user[@]}" mv /home/test/Videos "$moved"
"${user[@]}" mkdir -p "$folder"
mount --bind /home/test/Other "$folder"
request unprotect
mountpoint -q "$folder"
umount "$folder"
[[ $("${user[@]}" cat "$moved/Private/sample") == "video data" ]]
reject protect /mnt/data
request protect "$data"
mountpoint -q "$data"
if "${user[@]}" cat "$data/sample" 2>/dev/null; then exit 1; fi
request unlock "$data"
[[ $("${user[@]}" cat "$data/sample") == "data" ]]
request lock "$data"
request unprotect "$data"
[[ $("${user[@]}" cat "$data/sample") == "data" ]]
stop
echo "Folder lock and recovery checks passed"
SANDBOX
