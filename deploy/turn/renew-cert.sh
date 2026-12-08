#!/bin/sh
# Certbot runs this after each renewed lineage on the shared machine.
[ -n "${RENEWED_LINEAGE:-}" ] || exit 0
[ "$RENEWED_LINEAGE" = "$(readlink /opt/cubie/turn/certificate)" ] || exit 0
systemctl try-restart cubie-turn.service
