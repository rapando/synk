#!/bin/sh
# Profile `s3local`: SeaweedFS as a self-hosted S3-compatible store on this VM.
# (MinIO no longer publishes container images, so SeaweedFS, Apache-2.0, fills the
# role.) Writes the S3 identity file from the environment, then runs a single-node
# SeaweedFS (master + volume + filer + S3 gateway on :8333, compose network only).
# The one identity, synk-server's, may only list/read/write its own bucket.
set -eu

: "${SYNK_S3_ACCESS_KEY_ID:?set SYNK_S3_ACCESS_KEY_ID}"
: "${SYNK_S3_SECRET_ACCESS_KEY:?set SYNK_S3_SECRET_ACCESS_KEY}"
bucket="${SYNK_S3_BUCKET:-synk-holds}"

umask 077
cat >/tmp/s3.json <<EOF
{
  "identities": [
    {
      "name": "synk-server",
      "credentials": [
        {"accessKey": "$SYNK_S3_ACCESS_KEY_ID", "secretKey": "$SYNK_S3_SECRET_ACCESS_KEY"}
      ],
      "actions": ["Read:$bucket", "Write:$bucket", "List:$bucket"]
    }
  ]
}
EOF

exec weed server \
  -dir=/data \
  -ip=s3local \
  -ip.bind=0.0.0.0 \
  -volume.max=0 \
  -master.volumeSizeLimitMB=1024 \
  -s3 \
  -s3.port=8333 \
  -s3.config=/tmp/s3.json
