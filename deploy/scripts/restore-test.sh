#!/usr/bin/env bash
# Restores a dump (default: the newest in deploy/backups) into a throwaway PostgreSQL
# container and prints row counts, proving the backup can be restored. Touches
# nothing in the running stack. Run monthly (RUNBOOK.md "Backups").
#   deploy/scripts/restore-test.sh [path/to/synk-....dump]
set -euo pipefail

cd "$(dirname "$0")/.."
dir="${SYNK_BACKUP_DIR:-./backups}"
dump="${1:-$(ls -t "${dir}"/synk-*.dump 2>/dev/null | head -n 1 || true)}"
[ -n "${dump}" ] && [ -f "${dump}" ] || { echo "no dump found in ${dir}" >&2; exit 1; }

cid="$(docker run -d --rm -e POSTGRES_PASSWORD=restore-test postgres:17-alpine)"
trap 'docker rm -fv "${cid}" >/dev/null 2>&1 || true' EXIT
for _ in $(seq 1 60); do
  docker exec "${cid}" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1 && break
  sleep 1
done

docker cp "${dump}" "${cid}:/tmp/restore.dump"
docker exec "${cid}" createdb -U postgres synk
docker exec "${cid}" pg_restore -U postgres -d synk --no-owner --exit-on-error /tmp/restore.dump
docker exec "${cid}" psql -U postgres -d synk -At -c "
  SELECT 'migrations ' || count(*) FROM _sqlx_migrations
  UNION ALL SELECT 'devices ' || count(*) FROM devices
  UNION ALL SELECT 'contact_edges ' || count(*) FROM contact_edges
  UNION ALL SELECT 'invites ' || count(*) FROM invites
  UNION ALL SELECT 'held_files ' || count(*) FROM held_files;"
echo "restore test ok: ${dump}"
