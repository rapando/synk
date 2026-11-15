#!/usr/bin/env bash
# Runs ON THE VM (copied with deploy/ by ci-deploy.sh): pulls the server image from
# ghcr.io by digest and tags it synk-server:TAG.
#
#   pull-image.sh IMAGE_REF GHCR_USER TAG     the registry token is the first line of stdin
#
# The token is never an argument and never printed. `docker logout` runs on every exit,
# including failure, so credentials do not stay in ~/.docker/config.json.
set -euo pipefail

ref="${1:?usage: pull-image.sh IMAGE_REF GHCR_USER TAG}"
user="${2:?usage: pull-image.sh IMAGE_REF GHCR_USER TAG}"
tag="${3:?usage: pull-image.sh IMAGE_REF GHCR_USER TAG}"

trap 'docker logout ghcr.io > /dev/null 2>&1 || true' EXIT

# A previous run that streamed the image with `docker load` may have left it hanging.
pkill -u deploy -f '^docker load' || true

IFS= read -r token
[ -n "$token" ] || { echo "no registry token on stdin" >&2; exit 1; }
printf '%s' "$token" | timeout 60 docker login ghcr.io -u "$user" --password-stdin > /dev/null
unset token

timeout 600 docker pull --quiet "$ref" > /dev/null
docker logout ghcr.io > /dev/null 2>&1 || true
docker tag "$ref" "synk-server:$tag"
docker image inspect "synk-server:$tag" --format 'synk-server:{{index .RepoTags 0}} {{.Id}}' > /dev/null
echo "pulled $ref as synk-server:$tag"
