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
exec 9>/run/lock/cubie-deploy.lock
flock -w 10 9
systemctl is-active --quiet cubie-turn.service

check=$(mktemp -d "$root/.turn-activation.XXXXXX")
trap 'rm -rf "$check"' EXIT
sed "/^rtc:\$/r $staged" "$base" > "$check/new"
if cmp -s "$check/new" "$config" && cmp -s "$staged" "$active"; then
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

participants=$(python3 "$here/participants.py")
if [ "$participants" -ne 0 ]; then
    echo "Waiting to advertise TURN/TLS until $participants live participant(s) leave." >&2
    exit 75
fi

healthy() {
    for attempt in 1 2 3 4 5 6 7 8 9 10; do
        if curl -fsS -m 1 http://127.0.0.1:7880/ >/dev/null 2>&1 &&
            curl -fsS -m 1 http://127.0.0.1:4601/api/health >/dev/null 2>&1; then return 0; fi
        sleep 0.5
    done
    return 1
}

mv "$check/new" "$config"
if systemctl restart cubie-livekit.service && healthy; then
    install -m 644 "$staged" "$active"
    {
        sha256sum "$root/bin/livekit-server" "$config" /etc/systemd/system/cubie-livekit.service
        sed -n '/^LIVEKIT_KEYS=/p' "$root/secrets.env"
    } | sha256sum > "$check/revision"
    mv "$check/revision" "$root/.running-livekit"
    echo 'Cubie now advertises TURN/TLS.'
else
    mv "$check/previous" "$config"
    systemctl restart cubie-livekit.service
    healthy
    echo 'TURN/TLS activation failed. Restored the previous LiveKit configuration.' >&2
    exit 1
fi
