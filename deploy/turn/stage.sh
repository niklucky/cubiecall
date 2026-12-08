#!/bin/sh
# Run as root on the Cubie origin with the direct IPv4 hostname and certificate name.
# Starts the relay. The separate activation step changes LiveKit's advertised servers.
set -eu
umask 077
root=/opt/cubie/turn
here=$(cd "$(dirname "$0")" && pwd)
host=${1:?usage: stage.sh TURN_HOST CERTIFICATE_NAME}
name=${2:?usage: stage.sh TURN_HOST CERTIFICATE_NAME}
case "$host:$name" in *[!a-z0-9.:-]*) echo 'Expected DNS hostnames' >&2; exit 1 ;; esac
cert=/etc/letsencrypt/live/$name
port=5349

# The hostname must reach this listener directly and have a matching certificate.
ip=$(getent ahostsv4 "$host" | awk '{print $1}' | sort -u)
set -- $ip
test "$#" -eq 1
ip=$1
ip -o -4 address show scope global | awk '{split($4, address, "/"); print address[1]}' | grep -Fxq "$ip"
openssl x509 -in "$cert/fullchain.pem" -noout -ext subjectAltName | tr ', ' '\n' | grep -Fxq "DNS:$host"
openssl x509 -in "$cert/fullchain.pem" -noout -checkend 0 >/dev/null
test -x /usr/bin/turnserver
test -x /usr/sbin/nft

getent passwd cubie-turn >/dev/null || useradd --system --user-group --home-dir "$root" --no-create-home --shell /usr/sbin/nologin cubie-turn
install -d -m 750 -o root -g cubie "$root"
if [ ! -s "$root/secret" ]; then
    openssl rand -hex 32 > "$root/secret"
fi
chown root:cubie "$root/secret"
chmod 640 "$root/secret"
ln -sfn "$cert" "$root/certificate"

cat > "$root/turnserver.conf" <<EOF
listening-ip=$ip
relay-ip=$ip
tls-listening-port=$port
min-port=49152
max-port=65535
realm=$host
use-auth-secret
static-auth-secret=$(cat "$root/secret")
allowed-peer-ip=$ip
denied-peer-ip=0.0.0.0-255.255.255.255
denied-peer-ip=::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff
no-tcp
no-udp
no-dtls
no-tcp-relay
no-cli
no-multicast-peers
no-tlsv1
no-tlsv1_1
user-quota=8
log-file=stdout
pidfile=/run/cubie-turn/turnserver.pid
userdb=/run/cubie-turn/turndb
EOF

# Allow the SFU's media mux and replies to checks it sends from its own
# temporary ICE sockets. Other UDP destinations remain closed to the relay.
cat > "$root/egress.nft" <<EOF
add table inet cubie_turn
flush table inet cubie_turn
table inet cubie_turn {
    set ice_checks {
        type inet_service . inet_service;
        flags dynamic,timeout;
        timeout 1m;
        size 65536;
    }
    chain output {
        type filter hook output priority filter; policy accept;
        meta skuid "cubie" ip saddr $ip ip daddr $ip udp dport 49152-65535 update @ice_checks { udp dport . udp sport }
        meta skuid "cubie-turn" ip daddr $ip udp dport 7882 accept
        meta skuid "cubie-turn" ip daddr $ip udp sport . udp dport @ice_checks accept
        meta skuid "cubie-turn" meta l4proto udp drop
    }
}
EOF
nft -c -f "$root/egress.nft"

cat > "$root/livekit.staged.yaml" <<EOF
  turn_servers:
    - host: $host
      port: $port
      protocol: tls
      secret_file: $root/secret
  stun_servers:
    - global.stun.twilio.com:3478
    - stun.l.google.com:19302
    - stun1.l.google.com:19302
EOF
install -m 644 "$here/cubie-turn.service" /etc/systemd/system/cubie-turn.service
install -m 755 "$here/renew-cert.sh" /etc/letsencrypt/renewal-hooks/deploy/cubie-turn
systemctl daemon-reload
systemctl restart cubie-turn.service
for attempt in 1 2 3 4 5; do
    if timeout 2 openssl s_client -connect "$ip:$port" -servername "$host" -verify_hostname "$host" \
        -verify_return_error -brief </dev/null >/dev/null 2>&1; then
        systemctl enable cubie-turn.service
        echo "Started the Cubie TURN/TLS relay on $host:$port"
        exit 0
    fi
    sleep 0.5
done
echo 'The Cubie TURN/TLS listener did not become ready.' >&2
exit 1
