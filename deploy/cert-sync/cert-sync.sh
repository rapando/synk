#!/bin/sh
# Copies Caddy's certificate for relay.$SYNK_DOMAIN into /relay-cert for synk-server's
# QUIC address discovery (PROTOCOL.md §8.2 "Relay deployment").
#
# Why a copy: Caddy writes its keys mode 0600 as root inside its data volume, next to
# its ACME account key and every other site's key. synk-server runs as uid 10001 and
# should see exactly one key. This loop installs fullchain.pem (0444) and privkey.pem
# (0400) owned by 10001 into the shared relay-cert volume, which synk-server mounts
# read-only, and re-checks every SYNK_CERT_SYNC_SECS (default 300 s). A renewal is
# copied within that interval; synk-server re-reads the files every
# SYNK_RELAY_CERT_RELOAD_SECS, so no restart is needed.
#
# The issuer directory is not fixed (Let's Encrypt, ZeroSSL fallback, or Caddy's
# internal CA for local tests), so the newest matching certificate wins.
set -eu

: "${SYNK_DOMAIN:?SYNK_DOMAIN is not set}"
host="relay.${SYNK_DOMAIN}"
src_root="/caddy-data/caddy/certificates"
dst="/relay-cert"
owner="${SYNK_CERT_UID:-10001}"
every="${SYNK_CERT_SYNC_SECS:-300}"

log() { echo "cert-sync: $*"; }

sync_once() {
    # Newest certificate for the relay host across issuers.
    crt="$(ls -t "$src_root"/*/"$host"/"$host".crt 2>/dev/null | head -n 1 || true)"
    if [ -z "$crt" ]; then
        log "no certificate for $host yet (waiting for Caddy)"
        return 1
    fi
    key="${crt%.crt}.key"
    [ -s "$key" ] || { log "certificate without key at $(dirname "$crt")"; return 1; }
    if cmp -s "$crt" "$dst/fullchain.pem" && cmp -s "$key" "$dst/privkey.pem"; then
        return 0
    fi
    # Stage both files, then rename them back to back (rename is atomic per file).
    install -o "$owner" -g "$owner" -m 0400 "$key" "$dst/.privkey.pem.new"
    install -o "$owner" -g "$owner" -m 0444 "$crt" "$dst/.fullchain.pem.new"
    mv -f "$dst/.privkey.pem.new" "$dst/privkey.pem"
    mv -f "$dst/.fullchain.pem.new" "$dst/fullchain.pem"
    # Log the issuer directory only; never key material.
    log "installed certificate for $host from $(basename "$(dirname "$(dirname "$crt")")")"
}

while :; do
    # Poll every 10 s until the first certificate exists, then every $every s.
    if sync_once; then sleep "$every"; else sleep 10; fi
done
