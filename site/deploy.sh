#!/usr/bin/env bash
# Deploy the download site to the server (run by GitHub Actions; docs/RELEASING.md
# "Download site"). Usage:
#
#   site/deploy.sh <x.y.z | latest> [always | if-missing]
#
#   always      download the release's two files and upload them (release.yml, after
#               the files are attached to the GitHub Release)
#   if-missing  reuse the files already on the server; download them only when the
#               version's directory or manifest entry is missing (site.yml, default)
#
# Environment:
#   SITE_HOST          server name or IPv4 address; empty = not set up yet: print a
#                      notice and exit 0 (CI never fails before the server exists)
#   SITE_USER          SSH user (default synk-site), forced to rrsync on the server
#   SITE_PORT          SSH port (default 22)
#   SITE_SSH_KEY       private key (secret)
#   SITE_KNOWN_HOSTS   the server's known_hosts line(s) (secret)
#   GH_TOKEN, GITHUB_REPOSITORY   for `gh release download`
#
# Server layout (/srv/synk-site, the rrsync root): index.html site.css site.js fonts/
# favicon.svg favicon-32.png apple-touch-icon.png logo.svg
# screenshot-desktop.png screenshot-phone.png
# downloads/manifest.json downloads/<version>/{Synk-<v>-macos-arm64.zip,Synk-<v>-android.apk}.
# Order: binaries, then site assets, then manifest, then index.html, then pruning, so
# the page never links to a file that is not there yet. Keys never reach the log.
set -euo pipefail

version_arg="${1:?usage: site/deploy.sh <x.y.z|latest> [always|if-missing]}"
mode="${2:-if-missing}"
case "$mode" in always | if-missing) ;; *) echo "unknown mode '$mode'" >&2; exit 2 ;; esac

if [ -z "${SITE_HOST:-}" ]; then
  echo "::notice::Download site not configured (no SITE_HOST in the 'site' environment); skipping deploy. See docs/RELEASING.md \"Download site\"."
  exit 0
fi
if [ -z "${SITE_SSH_KEY:-}" ] || [ -z "${SITE_KNOWN_HOSTS:-}" ]; then
  echo "::error::SITE_HOST is set but SITE_SSH_KEY or SITE_KNOWN_HOSTS is missing (docs/RELEASING.md \"Download site\")." >&2
  exit 1
fi

host="$SITE_HOST"
user="${SITE_USER:-synk-site}"
port="${SITE_PORT:-22}"
[[ "$host" =~ ^[A-Za-z0-9.-]+$ ]] || { echo "SITE_HOST must be a host name or IPv4 address" >&2; exit 1; }
[[ "$user" =~ ^[a-z_][a-z0-9_-]*$ ]] || { echo "SITE_USER is not a valid user name" >&2; exit 1; }
[[ "$port" =~ ^[0-9]+$ ]] || { echo "SITE_PORT must be a number" >&2; exit 1; }

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
build=(python3 "$repo_root/site/build.py")
changelog="$repo_root/CHANGELOG.md"
version_re='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

if [ "$version_arg" = latest ]; then
  if ! tag="$(gh release view --repo "$GITHUB_REPOSITORY" --json tagName --jq .tagName 2>/dev/null)"; then
    echo "::notice::No GitHub Release yet; nothing to deploy."
    exit 0
  fi
  version="${tag#v}"
else
  version="${version_arg#v}"
fi
[[ "$version" =~ $version_re ]] || { echo "version '$version' is not x.y.z" >&2; exit 1; }

work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/synk-site.XXXXXX")"
cleanup() { [ -n "${work:-}" ] && [ -d "$work" ] && rm -rf -- "$work"; }
trap cleanup EXIT
[[ "$work" != *[[:space:]]* ]] || { echo "temp dir path contains spaces" >&2; exit 1; }

# SSH: only this key, only this host key, no prompts, no user config.
(
  umask 077
  printf '%s\n' "$SITE_SSH_KEY" > "$work/key"
  printf '%s\n' "$SITE_KNOWN_HOSTS" > "$work/known_hosts"
)
ssh_cmd="ssh -F /dev/null -p $port -i $work/key -o IdentitiesOnly=yes -o UserKnownHostsFile=$work/known_hosts -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=30 -o ServerAliveInterval=30"
remote="$user@$host"
rs() { rsync -e "$ssh_cmd" "$@"; }
# Uploaded files: world-readable (Caddy reads them through a read-only bind mount).
up=(-rtp "--chmod=D755,F644")

# 1. What is on the server now.
listing="$work/listing"
set +e
rs --list-only -r "$remote:downloads/" > "$listing" 2> "$work/list.err"
code=$?
set -e
if [ "$code" -ne 0 ]; then
  if [ "$code" -eq 23 ] && grep -q 'No such file or directory' "$work/list.err"; then
    echo "No downloads/ on the server yet: starting a new manifest."
    : > "$listing"
  else
    cat "$work/list.err" >&2
    echo "::error::Could not list downloads/ on the server (rsync exit $code)." >&2
    exit 1
  fi
fi
# `rsync --list-only` lines: perms size date time name (our names have no spaces).
remote_names="$(awk '{print $NF}' "$listing")"
remote_dirs="$(awk '$1 ~ /^d/ {print $NF}' "$listing")"

manifest="$work/manifest.json"
if grep -qxF 'manifest.json' <<< "$remote_names"; then
  rs "$remote:downloads/manifest.json" "$manifest"
fi

# Versions whose files are no longer on the server leave the page (never a dead link).
missing=()
while IFS= read -r v; do
  [ -n "$v" ] && [ "$v" != "$version" ] || continue
  if ! grep -qxF "$v/Synk-$v-macos-arm64.zip" <<< "$remote_names" \
    || ! grep -qxF "$v/Synk-$v-android.apk" <<< "$remote_names"; then
    echo "::warning::downloads/$v is incomplete on the server; removing it from the page."
    missing+=("$v")
  fi
done < <("${build[@]}" versions --manifest "$manifest")
if [ "${#missing[@]}" -gt 0 ]; then
  "${build[@]}" drop --manifest "$manifest" "${missing[@]}"
fi

# 2. Get the version's files when needed.
mac="Synk-$version-macos-arm64.zip"
apk="Synk-$version-android.apk"
need_files=false
if [ "$mode" = always ] \
  || ! grep -qxF "$version/$mac" <<< "$remote_names" \
  || ! grep -qxF "$version/$apk" <<< "$remote_names" \
  || ! "${build[@]}" versions --manifest "$manifest" | grep -qxF "$version"; then
  need_files=true
fi

upload="$work/upload"
mkdir -p "$upload"
if $need_files; then
  attached="$(gh release view "v$version" --repo "$GITHUB_REPOSITORY" --json assets --jq '.assets[].name')"
  if ! grep -qxF "$mac" <<< "$attached" || ! grep -qxF "$apk" <<< "$attached"; then
    if [ "$mode" = always ]; then
      echo "::error::Release v$version does not have $mac and $apk attached." >&2
      exit 1
    fi
    echo "::notice::Release v$version has no app files attached yet; release.yml deploys it once they are."
    exit 0
  fi
  mkdir -p "$upload/$version"
  gh release download "v$version" --repo "$GITHUB_REPOSITORY" --dir "$upload/$version" \
    --pattern "$mac" --pattern "$apk"
  pruned="$("${build[@]}" add --manifest "$manifest" --version "$version" \
    --assets "$upload/$version" --changelog "$changelog")"
  if grep -qxF "$version" <<< "$pruned"; then
    echo "::notice::$version is older than every version kept on the server; not uploading its files."
    rm -rf -- "${upload:?}/$version"
  fi
fi

# 3. Render the page for the newest version in the manifest.
web="$work/web"
"${build[@]}" render --manifest "$manifest" --changelog "$changelog" --out "$web" > /dev/null
current="$("${build[@]}" versions --manifest "$manifest" | head -n 1)"

# 4. Upload: binaries first (files appear together, under their final names), then
# the page's assets, the manifest, and index.html last.
if [ -d "$upload/$version" ]; then
  echo "Uploading $mac and $apk"
  rs "${up[@]}" --delay-updates "$upload/" "$remote:downloads/"
fi
rs "${up[@]}" --checksum "$web/site.css" "$web/site.js" "$web/fonts" \
  "$web/favicon.svg" "$web/favicon-32.png" "$web/apple-touch-icon.png" "$web/logo.svg" \
  "$web/screenshot-desktop.png" "$web/screenshot-phone.png" \
  "$remote:./"
rs "${up[@]}" --checksum "$manifest" "$remote:downloads/manifest.json"
rs "${up[@]}" --checksum "$web/index.html" "$remote:index.html"

# 5. Prune version directories the manifest no longer lists (keeps the newest 5).
kept="$("${build[@]}" versions --manifest "$manifest")"
filters=()
while IFS= read -r dir; do
  [[ "$dir" =~ $version_re ]] || continue
  grep -qxF "$dir" <<< "$kept" && continue
  echo "Removing downloads/$dir"
  filters+=("--include=/$dir/***")
done <<< "$remote_dirs"
if [ "${#filters[@]}" -gt 0 ]; then
  mkdir -p "$work/empty"
  rs -r --delete "${filters[@]}" --exclude='*' "$work/empty/" "$remote:downloads/"
fi

echo "Download site updated: version $current (kept: $(tr '\n' ' ' <<< "$kept"))"
