#!/usr/bin/env bash
# End-to-end test of the real app (app/integration_test/e2e_test.dart) against a
# local synk-server, with synk-cli as the second device (scripts/e2e/peer_driver.py).
#
#   scripts/e2e/run.sh macos
#   scripts/e2e/run.sh android [DEVICE_ID]     (default: the first emulator in `adb devices`)
#
# Starts a throwaway PostgreSQL container (Docker), the server on loopback ports, and
# the peer driver; on Android the emulator reaches all three through `adb reverse`, so
# the app and synk-cli use the same server and relay URLs. Screenshots go to
# $SYNK_E2E_SHOTS (default: <work dir>/shots); the work dir is kept with the logs when
# SYNK_E2E_WORK is set, deleted otherwise.
set -euo pipefail

target="${1:?usage: run.sh macos|android [DEVICE_ID]}"
device="${2:-}"
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

if ! docker info >/dev/null 2>&1; then
    echo "Docker is not running (start Docker Desktop: open -a Docker)." >&2
    exit 1
fi

keep_work=1
work="${SYNK_E2E_WORK:-}"
if [ -z "$work" ]; then
    work="$(mktemp -d)"
    keep_work=0
fi
mkdir -p "$work"
shots="${SYNK_E2E_SHOTS:-$work/shots}"
run_id="${SYNK_E2E_RUN:-$(date +%s | tail -c 9)}"

case "$target" in
    macos) device="macos" ;;
    android)
        if [ -z "$device" ]; then
            device="$(adb devices | awk '/^emulator-[0-9]+\tdevice/ {print $1; exit}')"
        fi
        [ -n "$device" ] || { echo "No Android emulator is running (adb devices)." >&2; exit 1; }
        ;;
    *) echo "usage: run.sh macos|android [DEVICE_ID]" >&2; exit 2 ;;
esac

cargo build --locked -p synk-server -p synk-cli
cli="$root/target/debug/synk-cli"

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'; }
api="$(free_port)"
relay="$(free_port)"
drv="$(free_port)"

cid=""
spid=""
dpid=""
cleanup() {
    [ -n "$dpid" ] && kill "$dpid" >/dev/null 2>&1 || true
    [ -n "$spid" ] && kill "$spid" >/dev/null 2>&1 || true
    [ -n "$cid" ] && docker rm -f "$cid" >/dev/null 2>&1 || true
    if [ "$target" = android ]; then
        for p in "$api" "$relay" "$drv"; do adb -s "$device" reverse --remove "tcp:$p" >/dev/null 2>&1 || true; done
        adb -s "$device" shell "rm -f /sdcard/Download/Synk/e2e-${run_id}-*" >/dev/null 2>&1 || true
    else
        rm -f "$HOME/Downloads/Synk/e2e-${run_id}-"* || true
    fi
    if [ "$keep_work" = 0 ]; then rm -rf "$work"; fi
}
trap cleanup EXIT

cid="$(docker run -d --rm --label synk-e2e=1 -e POSTGRES_PASSWORD=synk -p 127.0.0.1::5432 postgres:17-alpine)"
pg="$(docker port "$cid" 5432/tcp | head -n1 | sed 's/.*://')"
for _ in $(seq 1 180); do
    docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
    sleep 0.5
done

# Rate limits are raised: one run registers three devices and makes several invites,
# logins and holds within a minute.
SYNK_DATABASE_URL="postgres://postgres:synk@127.0.0.1:${pg}/postgres" \
SYNK_LISTEN_ADDR="127.0.0.1:${api}" \
SYNK_RELAY_HTTP_ADDR="127.0.0.1:${relay}" \
SYNK_RELAY_PUBLIC_URL="http://127.0.0.1:${relay}" \
SYNK_HOLD_STORAGE=fs SYNK_HOLD_FS_ROOT="$work/holds" \
SYNK_RATE_REGISTER_CHALLENGE_PER_IP=200/min SYNK_RATE_REGISTER_PER_IP=200/min \
SYNK_RATE_LOGIN_PER_KEY=100/min SYNK_RATE_LOGIN_PER_IP=600/min \
SYNK_RATE_INVITE_USE_PER_DEVICE=100/min SYNK_RATE_INVITE_USE_PER_IP=500/h \
SYNK_RATE_INVITE_CREATE_PER_DEVICE=200/h SYNK_RATE_HOLD_CREATE_PER_DEVICE=300/h \
    "$root/target/debug/synk-server" >"$work/server.log" 2>&1 &
spid=$!
for _ in $(seq 1 120); do
    curl -fsS "http://127.0.0.1:${api}/healthz" >/dev/null 2>&1 && break
    kill -0 "$spid" 2>/dev/null || { cat "$work/server.log" >&2; exit 1; }
    sleep 0.5
done

helper=""
if [ "$target" = macos ] && command -v swiftc >/dev/null 2>&1; then
    # Window number of the app for `screencapture -l` (needs Screen Recording
    # permission for the terminal; without it the shots show the desktop).
    helper="$work/winid"
    swiftc -O "$root/scripts/e2e/winid.swift" -o "$helper" >/dev/null 2>&1 || helper=""
fi

python3 "$root/scripts/e2e/peer_driver.py" --cli "$cli" \
    --server "http://127.0.0.1:${api}" --relay "http://127.0.0.1:${relay}" \
    --work "$work/peers" --shots "$shots" --port "$drv" \
    --android-serial "$device" --window-id-helper "$helper" >"$work/driver.log" 2>&1 &
dpid=$!
for _ in $(seq 1 40); do
    curl -fsS -X POST "http://127.0.0.1:${drv}/ping" >/dev/null 2>&1 && break
    sleep 0.25
done

if [ "$target" = android ]; then
    for p in "$api" "$relay" "$drv"; do adb -s "$device" reverse "tcp:$p" "tcp:$p" >/dev/null; done
fi

status=0
(
    cd app
    flutter test integration_test/e2e_test.dart -d "$device" \
        --dart-define=SYNK_SERVER_URL="http://127.0.0.1:${api}" \
        --dart-define=SYNK_RELAY_URL="http://127.0.0.1:${relay}" \
        --dart-define=SYNK_INSECURE_KEYS=true \
        --dart-define=SYNK_E2E_DRIVER="http://127.0.0.1:${drv}" \
        --dart-define=SYNK_E2E_RUN="$run_id"
) || status=$?

echo "--- peer driver log ---"
cat "$work/driver.log"
if [ "$status" != 0 ]; then
    echo "--- server log (last 40 lines) ---" >&2
    tail -n 40 "$work/server.log" >&2
fi
echo "Screenshots: $shots"
exit "$status"
