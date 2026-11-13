#!/bin/sh
# Profile `s3local`, one-shot and idempotent (runs on every `up`): creates the bucket
# and gives it a 7-day TTL, the third safety net behind the server's sweeper and its
# expiry check on every read (PROTOCOL.md §7.3). Uses SeaweedFS's admin shell over the
# compose network; no S3 admin credentials exist.
set -eu

bucket="${SYNK_S3_BUCKET:-synk-holds}"
master="s3local:9333"

i=0
until echo "cluster.check" | weed shell -master="$master" >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -lt 60 ] || { echo "s3local-init: SeaweedFS did not come up" >&2; exit 1; }
    sleep 2
done

if ! echo "s3.bucket.list" | weed shell -master="$master" 2>/dev/null | grep -qw "$bucket"; then
    echo "s3.bucket.create -name $bucket" | weed shell -master="$master"
fi
# Everything stored under the bucket expires after 7 days.
printf 'lock\nfs.configure -locationPrefix=/buckets/%s/ -ttl=7d -apply\nunlock\n' "$bucket" \
  | weed shell -master="$master" >/dev/null
echo "s3local-init: bucket $bucket ready (7-day TTL, bucket-scoped identity)"
