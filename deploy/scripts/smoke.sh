#!/bin/sh
# Smoke test of a Synk deployment, entirely through the proxy:
#   API https://api.$SYNK_DOMAIN, relay https://relay.$SYNK_DOMAIN, invite page
#   https://$SYNK_DOMAIN. Health, relay HTTP + WebSocket upgrade + generate_204 over
#   plain HTTP, invite page, assetlinks.json, register + login of two throwaway
#   devices, contacts, invite link, /v1/events, presence through the relay, and a
#   hold round trip.
#
# Production (from a machine with synk-cli, after DNS and certificates are live):
#   SYNK_DOMAIN=example.com SYNK_CLI="cargo run -q --release -p synk-cli --" \
#     deploy/scripts/smoke.sh
# Local (`just deploy-up-local` runs it in the `smoke` container): trusts Caddy's
# local CA in that container only, and because the iroh relay client in synk-cli
# trusts only public CAs, the device that goes online uses Caddy's plain-HTTP relay
# listener (SMOKE_RELAY_URL=http://caddy:8081, local overlay only).
#
# Each run registers two new usernames (smoke_<time>_a/_b); they stay taken until the
# 90-day release.
#
# SMOKE_ACCOUNTS=0: stop after the checks that need no account (health, relay, plain
# HTTP, invite page, assetlinks.json); synk-cli is then not needed. GitHub Actions
# (deploy.yml) runs it this way after every production deploy: it never registers
# throwaway accounts there, and with SYNK_REQUIRE_APPROVAL=true they would stay pending.
set -eu

D="${SYNK_DOMAIN:?set SYNK_DOMAIN}"
CLI="${SYNK_CLI:-synk-cli}"
API="https://api.$D"
RELAY="https://relay.$D"
ONLINE_RELAY="${SMOKE_RELAY_URL:-$RELAY}"
WORK="$(mktemp -d)"
T="$(date +%s)"
A="smoke_${T}_a"
B="smoke_${T}_b"
step() { printf '\n== %s\n' "$*"; }
fail() { echo "SMOKE FAILED: $*" >&2; exit 1; }
cli() { $CLI "$@"; }

if [ "${SMOKE_TRUST_CADDY_CA:-0}" = 1 ]; then
    step "trust Caddy's local CA (this container only)"
    cp /caddy-data/caddy/pki/authorities/local/root.crt \
       /usr/local/share/ca-certificates/caddy-local.crt
    update-ca-certificates >/dev/null 2>&1
    echo ok
fi

step "GET $API/healthz"
curl -fsS "$API/healthz"; echo

step "relay over TLS: $RELAY/ and /generate_204"
curl -fsS -o /dev/null -w '%{http_code}\n' "$RELAY/"
code="$(curl -sS -o /dev/null -w '%{http_code}' "$RELAY/generate_204")"
[ "$code" = 204 ] || fail "https generate_204 answered $code"
echo "204"

step "relay WebSocket upgrade through the proxy (expect 101, then the relay handshake)"
# A plain curl cannot speak the relay protocol; 101 proves the upgrade passes Caddy.
hdrs="$(curl -sS --http1.1 -m 3 -o /dev/null -D - \
  -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
  -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
  -H 'Sec-WebSocket-Protocol: iroh-relay-v1' \
  "$RELAY/relay" 2>/dev/null || true)"
echo "$hdrs" | head -n 1
echo "$hdrs" | head -n 1 | grep -q ' 101' || fail "relay upgrade not passed through"

step "plain HTTP: http://relay.$D/generate_204 must NOT redirect; other paths must"
code="$(curl -sS -o /dev/null -w '%{http_code}' "http://relay.$D/generate_204")"
[ "$code" = 204 ] || fail "http generate_204 answered $code"
code="$(curl -sS -o /dev/null -w '%{http_code}' "http://relay.$D/")"
[ "$code" = 308 ] || fail "http relay / answered $code (expected 308 redirect)"
code="$(curl -sS -o /dev/null -w '%{http_code}' "http://api.$D/healthz")"
[ "$code" = 308 ] || [ "$code" = 301 ] || fail "http api answered $code (expected redirect)"
echo "204 / redirect ok"

step "invite page and assetlinks.json"
curl -fsS "https://$D/i/SMOKEtokenSMOKEtokenSMOKEtoken0123456789abc" | grep -q 'invite.js' \
  || fail "invite page"
curl -fsS -D - -o "$WORK/assetlinks.json" "https://$D/.well-known/assetlinks.json" \
  | grep -i '^content-type: application/json' >/dev/null || fail "assetlinks content type"
jq -e 'type == "array"' "$WORK/assetlinks.json" >/dev/null || fail "assetlinks not JSON"
cat "$WORK/assetlinks.json"; echo

if [ "${SMOKE_ACCOUNTS:-1}" = 0 ]; then
    printf '\nSMOKE OK (SMOKE_ACCOUNTS=0: account, contact, presence, and hold checks skipped)\n'
    exit 0
fi

step "register and log in two devices"
cli register --server "$API" --keys "$WORK/alice" "$A"
cli register --server "$API" --keys "$WORK/bob" "$B"
cli login --server "$API" --keys "$WORK/alice"
cli login --server "$API" --keys "$WORK/bob"

step "connect them (mutual add)"
cli contacts add --server "$API" --keys "$WORK/alice" "$B"
cli contacts add --server "$API" --keys "$WORK/bob" "$A"
cli contacts list --server "$API" --keys "$WORK/alice" | tee "$WORK/contacts.txt"
BOB_KEY="$(sed -n 's/^ *device key //p' "$WORK/contacts.txt" | head -n 1)"
[ -n "$BOB_KEY" ] || fail "no contact device key"

step "invite link uses https://$D/i/<token>"
cli invite create --server "$API" --keys "$WORK/alice" | grep -q "^link https://$D/i/" \
  || fail "invite link"
echo ok

step "events WebSocket (bob) + presence (alice online through the proxy's relay)"
cli events --server "$API" --keys "$WORK/bob" --count 2 >"$WORK/events.txt" 2>&1 &
EV=$!
sleep 2
# A release-built synk-cli accepts a plain http:// relay off loopback only with
# --allow-plain-http (security review L4); only the local overlay's relay is one.
PLAIN=""
case "$ONLINE_RELAY" in http://*) PLAIN="--allow-plain-http" ;; esac
# shellcheck disable=SC2086 # $PLAIN is empty or one flag
cli presence publish --server "$API" --keys "$WORK/alice" --relay "$ONLINE_RELAY" $PLAIN \
  --seconds 12 >"$WORK/online.txt" 2>&1 &
ON=$!
sleep 8
cli presence get --server "$API" --keys "$WORK/bob" "@$A" | tee "$WORK/presence.txt"
grep -q '^online' "$WORK/presence.txt" || { cat "$WORK/online.txt"; fail "alice not online"; }
wait "$ON" || { cat "$WORK/online.txt"; fail "presence publish"; }
wait "$EV" || true
cat "$WORK/events.txt"
grep -q '"presence_snapshot"\|PresenceSnapshot\|presence' "$WORK/events.txt" \
  || fail "no events over /v1/events"

step "hold round trip (alice -> bob) against the compose storage"
head -c 64 /dev/urandom >"$WORK/header.bin"
head -c 1016 /dev/urandom >"$WORK/seg0.bin"
cli hold create --server "$API" --keys "$WORK/alice" --to "$BOB_KEY" --size 1000 \
  --header-len 64 | tee "$WORK/hold.txt"
HOLD="$(sed -n 's/^hold //p' "$WORK/hold.txt")"
cli hold put-header --server "$API" --keys "$WORK/alice" "$HOLD" "$WORK/header.bin"
cli hold put-chunk --server "$API" --keys "$WORK/alice" "$HOLD" 0 "$WORK/seg0.bin"
cli hold complete --server "$API" --keys "$WORK/alice" "$HOLD"
cli hold list --server "$API" --keys "$WORK/bob" receiver
cli hold get-header --server "$API" --keys "$WORK/bob" "$HOLD" "$WORK/header.out"
cli hold get-chunk --server "$API" --keys "$WORK/bob" "$HOLD" 0 "$WORK/seg0.out"
cmp "$WORK/header.bin" "$WORK/header.out" || fail "header differs"
cmp "$WORK/seg0.bin" "$WORK/seg0.out" || fail "segment differs"
# The receipt is opaque to the server (the engine signs a real one); any bytes do here.
head -c 128 /dev/urandom >"$WORK/receipt.bin"
cli hold delivered --server "$API" --keys "$WORK/bob" "$HOLD" "$WORK/receipt.bin"
cli hold status --server "$API" --keys "$WORK/alice" "$HOLD" | tee "$WORK/status.txt"
grep -qi 'state delivered' "$WORK/status.txt" || fail "hold not delivered"

printf '\nSMOKE OK\n'
