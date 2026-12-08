#!/bin/sh
# Advertise the staged relay after the last participant leaves LiveKit.
set -eu
umask 077
root=/opt/cubie
here=$(cd "$(dirname "$0")" && pwd)
base=$here/../livekit.yaml
staged=$root/turn/livekit.staged.yaml
active=$root/turn/livekit.yaml
config=$root/livekit.yaml
revision=$root/.running-livekit
exec 9>/run/lock/cubie-deploy.lock
flock -w 10 9
systemctl is-active --quiet cubie-turn.service
[ -s "$staged" ] && grep -qx '  turn_servers:' "$staged" || { echo 'No staged TURN configuration.' >&2; exit 1; }
[ "$(grep -cx 'rtc:' "$base")" = 1 ] || { echo 'Expected one rtc section in the LiveKit configuration.' >&2; exit 1; }

check=$(mktemp -d "$root/.turn-activation.XXXXXX")
changed=false
restore_file() {
    if [ -e "$1" ]; then mv "$1" "$2"; else rm -f "$2"; fi
}
finish() {
    status=$?
    trap - EXIT HUP INT TERM
    if [ "$changed" = true ]; then
        restored=true
        restore_file "$check/previous-fragment" "$active" || restored=false
        restore_file "$check/previous-revision" "$revision" || restored=false
        if mv "$check/previous" "$config" && systemctl restart cubie-livekit.service && healthy && [ "$restored" = true ]; then
            echo 'TURN/TLS activation failed. Restored the previous LiveKit configuration.' >&2
        else
            echo 'TURN/TLS activation failed and rollback could not finish.' >&2
        fi
        status=1
    fi
    rm -rf "$check"
    exit "$status"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM
install -m 644 "$staged" "$check/fragment"
sed "/^rtc:\$/r $check/fragment" "$base" > "$check/new"
if cmp -s "$check/new" "$config" && cmp -s "$check/fragment" "$active"; then
    echo 'Cubie TURN/TLS is already advertised.'
    exit 0
fi
if [ -f "$active" ]; then
    sed "/^rtc:\$/r $active" "$base" > "$check/expected"
else
    cp "$base" "$check/expected"
fi
cmp -s "$check/expected" "$config" || { echo 'LiveKit configuration differs from this checkout.' >&2; exit 1; }
cp -p "$config" "$check/previous"
chmod 644 "$check/new"
new_hash=$(sha256sum "$check/new")
binary_hash=$(sha256sum "$root/bin/livekit-server")
unit_hash=$(sha256sum /etc/systemd/system/cubie-livekit.service)
keys_line=$(sed -n '/^LIVEKIT_KEYS=/p' "$root/secrets.env")
printf '%s\n%s  %s\n%s\n%s\n' "$binary_hash" "${new_hash%% *}" "$config" "$unit_hash" "$keys_line" |
    sha256sum > "$check/revision"
if [ -e "$active" ]; then cp -p "$active" "$check/previous-fragment"; fi
if [ -e "$revision" ]; then cp -p "$revision" "$check/previous-revision"; fi

healthy() {
    for attempt in 1 2 3 4 5 6 7 8 9 10; do
        if curl -fsS -m 1 http://127.0.0.1:7880/ >/dev/null 2>&1 &&
            curl -fsS -m 1 http://127.0.0.1:4601/api/health >/dev/null 2>&1; then return 0; fi
        sleep 0.5
    done
    return 1
}

participants=$(python3 "$here/participants.py")
if [ "$participants" -ne 0 ]; then
    echo "Waiting to advertise TURN/TLS until $participants live participant(s) leave." >&2
    exit 75
fi

changed=true
mv "$check/new" "$config"
systemctl restart cubie-livekit.service && healthy || exit 1
mv "$check/fragment" "$active"
mv "$check/revision" "$revision"
changed=false
echo 'Cubie now advertises TURN/TLS.'
