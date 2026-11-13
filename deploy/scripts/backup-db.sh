#!/usr/bin/env bash
# Dumps the Synk database to deploy/backups (SYNK_BACKUP_DIR) in pg_dump custom format,
# checks the dump is readable, and deletes dumps older than SYNK_BACKUP_KEEP_DAYS
# (default 14). Run from cron as the deploy user (RUNBOOK.md "Backups"):
#   15 3 * * * /opt/synk/deploy/scripts/backup-db.sh >>/var/log/synk-backup.log 2>&1
# Held files are not backed up: they are encrypted, expire within 24 h, and a lost
# hold is re-sent by the sender.
set -euo pipefail

cd "$(dirname "$0")/.."
keep_days="${SYNK_BACKUP_KEEP_DAYS:-14}"
ts="$(date -u +%Y%m%dT%H%M%SZ)"
name="synk-${ts}.dump"

docker compose exec -T postgres pg_dump -U synk -d synk --format=custom --file="/backups/${name}"
# A dump that pg_restore cannot list is useless; fail loudly (cron mails the output).
docker compose exec -T postgres pg_restore --list "/backups/${name}" >/dev/null
docker compose exec -T postgres find /backups -maxdepth 1 -name 'synk-*.dump' \
  -mtime "+${keep_days}" -delete
echo "$(date -u +%FT%TZ) backup ok: ${name}"
