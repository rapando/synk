#!/usr/bin/env bash
# Production deploy driver for GitHub Actions (.github/workflows/deploy.yml). Runs on
# the runner and talks to the VM over SSH. Settings come only from environment
# variables (GitHub variables and secrets of the `production` environment; every one
# is described in domain.env at the repository root).
#
#   ci-deploy.sh config               check the settings; write configured/arch/ref/tag
#                                     to $GITHUB_OUTPUT. No SERVER_HOST: notice, configured=false
#   ci-deploy.sh access [true|false]  make sure `deploy` can log in with DEPLOY_SSH_KEY;
#                                     if it cannot and root credentials exist, bootstrap
#                                     the VM as root (server-bootstrap.sh provision, check
#                                     the deploy login, then harden sshd, then check that
#                                     root is refused). The argument is the workflow's
#                                     `bootstrap` input; it only changes the messages.
#   ci-deploy.sh deploy IMAGE TAG     copy deploy/ to /opt/synk/deploy, write its .env,
#                                     pull IMAGE (ghcr.io/...@sha256:...) on the VM with
#                                     GHCR_TOKEN/GHCR_USER, tag it synk-server:TAG,
#                                     `docker compose up`
#   ci-deploy.sh health               wait for https://api.$SYNK_DOMAIN/healthz
#
# DEPLOY_SRC: the deploy/ directory to copy (default: the one holding this script).
# Secrets are written only to files under a private temporary directory that is
# removed on exit, and to the VM; nothing here prints them.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY_USER=deploy
REMOTE_DIR=/opt/synk/deploy
SERVER_UID=10001
semver_re='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

die() { echo "::error::$*" >&2; exit 1; }
notice() { echo "::notice::$*"; }
log() { printf '\n== %s\n' "$*"; }

# --- settings ----------------------------------------------------------------------

# Every value placed in .env: one line, no single quote (values are written '...').
check_value() {
  local name="$1" value="$2"
  [[ "$value" != *$'\n'* && "$value" != *$'\r'* ]] || die "$name must be a single line"
  [[ "$value" != *"'"* ]] || die "$name must not contain a single quote (')"
}

check_ssh_settings() {
  host="${SERVER_HOST:-}"
  [[ "$host" =~ ^[A-Za-z0-9.-]+$ ]] || die "SERVER_HOST must be a host name or IPv4 address"
  arch="${SERVER_ARCH:-amd64}"
  [[ "$arch" =~ ^(amd64|arm64)$ ]] || die "SERVER_ARCH must be amd64 or arm64"
  root_user="${SERVER_ROOT_USER:-root}"
  [[ "$root_user" =~ ^[a-z_][a-z0-9_-]*$ ]] || die "SERVER_ROOT_USER is not a valid user name"

  [ -n "${DEPLOY_SSH_KEY:-}" ] || die "Secret DEPLOY_SSH_KEY is missing (production environment). Create it: ssh-keygen -t ed25519 -N '' -C synk-deploy -f deploy_key; then gh secret set DEPLOY_SSH_KEY --env production < deploy_key (domain.env)."
  [ -n "${SERVER_KNOWN_HOSTS:-}" ] || die "Secret SERVER_KNOWN_HOSTS is missing (production environment). Get it with ssh-keyscan and check the fingerprint (domain.env)."
}

check_settings() {
  check_ssh_settings

  domain="${SYNK_DOMAIN:-}"
  [[ "$domain" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$ ]] \
    || die "Variable SYNK_DOMAIN must be a lower-case domain such as synk.net"
  [[ "${SYNK_ACME_EMAIL:-}" =~ ^[^@[:space:]\']+@[^@[:space:]\']+\.[^@[:space:]\']+$ ]] \
    || die "Variable SYNK_ACME_EMAIL must be an e-mail address (Let's Encrypt contact)"

  # Stable by design: generating one here would lock the database on the next run.
  [ -n "${SYNK_DB_PASSWORD:-}" ] \
    || die "Secret SYNK_DB_PASSWORD is missing. Create it once and never change it: openssl rand -hex 32 | gh secret set SYNK_DB_PASSWORD --env production (domain.env)."
  [[ "$SYNK_DB_PASSWORD" =~ ^[A-Za-z0-9._~-]{16,}$ ]] \
    || die "Secret SYNK_DB_PASSWORD must be at least 16 URL-safe characters (it goes into a URL): use openssl rand -hex 32"

  approval="${SYNK_REQUIRE_APPROVAL:-true}"
  [[ "$approval" =~ ^(true|false)$ ]] || die "Variable SYNK_REQUIRE_APPROVAL must be true or false"
  if [ -n "${SYNK_ADMIN_PASSWORD:-}" ]; then
    check_value SYNK_ADMIN_PASSWORD "$SYNK_ADMIN_PASSWORD"
    [ "${#SYNK_ADMIN_PASSWORD}" -ge 12 ] || die "Secret SYNK_ADMIN_PASSWORD must be at least 12 characters: openssl rand -base64 24"
  elif [ "$approval" = true ]; then
    die "Secret SYNK_ADMIN_PASSWORD is missing. With SYNK_REQUIRE_APPROVAL=true new accounts wait for approval in https://api.$domain/admin, which needs it: openssl rand -base64 24 | gh secret set SYNK_ADMIN_PASSWORD --env production"
  fi

  hold_storage="${SYNK_HOLD_STORAGE:-fs}"
  case "$hold_storage" in
    fs)
      holds_dir="${SYNK_HOLDS_DIR:-/srv/synk-holds}"
      [[ "$holds_dir" =~ ^/[A-Za-z0-9._/-]+$ ]] || die "Variable SYNK_HOLDS_DIR must be a plain absolute path"
      ;;
    s3)
      local v
      for v in SYNK_S3_ENDPOINT SYNK_S3_BUCKET SYNK_S3_ACCESS_KEY_ID SYNK_S3_SECRET_ACCESS_KEY; do
        [ -n "${!v:-}" ] || die "SYNK_HOLD_STORAGE=s3 needs $v (domain.env)"
        check_value "$v" "${!v}"
      done
      [[ "$SYNK_S3_ENDPOINT" =~ ^https:// ]] || die "Variable SYNK_S3_ENDPOINT must start with https://"
      ;;
    *) die "Variable SYNK_HOLD_STORAGE must be fs or s3" ;;
  esac

  [[ "${SYNK_ANDROID_PACKAGE:-dev.synk.synk}" =~ ^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$ ]] \
    || die "Variable SYNK_ANDROID_PACKAGE is not an Android application id"
  [[ "${SYNK_ANDROID_CERT_SHA256:-}" =~ ^[0-9A-Fa-f:,]*$ ]] \
    || die "Variable SYNK_ANDROID_CERT_SHA256 must be AA:BB:...:FF fingerprints, comma-separated"
  # Empty: the download page on the apex; "none": no "Get Synk" link on the invite page.
  download_url="${SYNK_APP_DOWNLOAD_URL:-https://$domain/}"
  if [ "$download_url" = none ]; then download_url=""; fi
  [[ -z "$download_url" || "$download_url" =~ ^https://[^[:space:]\']+$ ]] \
    || die "Variable SYNK_APP_DOWNLOAD_URL must be empty or an https:// URL"

  if [ -n "${SYNK_FCM_PROJECT_ID:-}" ] || [ -n "${SYNK_FCM_SERVICE_ACCOUNT_JSON:-}" ]; then
    [ -n "${SYNK_FCM_PROJECT_ID:-}" ] && [ -n "${SYNK_FCM_SERVICE_ACCOUNT_JSON:-}" ] \
      || die "Push needs both the SYNK_FCM_PROJECT_ID variable and the SYNK_FCM_SERVICE_ACCOUNT_JSON secret (or neither)"
    [[ "$SYNK_FCM_PROJECT_ID" =~ ^[a-z][a-z0-9-]{4,}$ ]] || die "Variable SYNK_FCM_PROJECT_ID is not a Firebase project id"
    printf '%s' "$SYNK_FCM_SERVICE_ACCOUNT_JSON" | python3 -c 'import json,sys; json.load(sys.stdin)' 2> /dev/null \
      || die "Secret SYNK_FCM_SERVICE_ACCOUNT_JSON is not valid JSON"
  fi
  [[ "${SYNK_LOG:-info}" =~ ^[A-Za-z0-9_=,:.-]+$ ]] || die "Variable SYNK_LOG is not a tracing filter"
  check_extra
}

# Keys this script writes; SYNK_SERVER_ENV_EXTRA may not repeat them.
managed_keys=(SYNK_DOMAIN SYNK_ACME_EMAIL SYNK_DB_PASSWORD SYNK_IMAGE SYNK_COMPOSE_PROJECT
  SYNK_ENV_FILE SYNK_SITE_DIR SYNK_APP_DOWNLOAD_URL SYNK_ANDROID_PACKAGE
  SYNK_ANDROID_CERT_SHA256 SYNK_RUN_MIGRATIONS SYNK_REQUIRE_APPROVAL SYNK_ADMIN_PASSWORD
  SYNK_HOLD_STORAGE SYNK_HOLDS_DIR SYNK_S3_ENDPOINT SYNK_S3_REGION SYNK_S3_BUCKET
  SYNK_S3_ACCESS_KEY_ID SYNK_S3_SECRET_ACCESS_KEY SYNK_S3_PATH_STYLE SYNK_S3_PREFIX
  SYNK_S3_ALLOW_HTTP SYNK_FCM_PROJECT_ID SYNK_FCM_CREDENTIALS_PATH SYNK_LOG SYNK_LOG_FORMAT)

# SYNK_SERVER_ENV_EXTRA: optional variable, extra KEY=value lines for .env (rate limits,
# quotas, resource limits; names from deploy/.env.example and server/.env.example).
check_extra() {
  local line key managed
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]] && continue
    [[ "$line" =~ ^(SYNK_[A-Z0-9_]+)=([^\'[:space:]]*)$ ]] \
      || die "SYNK_SERVER_ENV_EXTRA: each line must be SYNK_NAME=value (no spaces or quotes)"
    key="${BASH_REMATCH[1]}"
    for managed in "${managed_keys[@]}"; do
      [ "$key" != "$managed" ] \
        || die "SYNK_SERVER_ENV_EXTRA must not set $key (it has its own GitHub variable or secret)"
    done
  done <<< "${SYNK_SERVER_ENV_EXTRA:-}"
}

kv() { check_value "$1" "$2"; printf "%s='%s'\n" "$1" "$2"; }

# The VM's /opt/synk/deploy/.env: docker compose substitution + synk-server's env_file.
render_env() {
  local tag="$1" line
  echo "# Written by GitHub Actions (.github/workflows/deploy.yml) on $(date -u +%FT%TZ)."
  echo "# Do not edit: the next deploy replaces it. Change GitHub variables/secrets instead."
  kv SYNK_DOMAIN "$domain"
  kv SYNK_ACME_EMAIL "$SYNK_ACME_EMAIL"
  kv SYNK_DB_PASSWORD "$SYNK_DB_PASSWORD"
  kv SYNK_IMAGE "synk-server:$tag"
  kv SYNK_COMPOSE_PROJECT synk
  kv SYNK_ENV_FILE .env
  kv SYNK_SITE_DIR /srv/synk-site
  kv SYNK_APP_DOWNLOAD_URL "$download_url"
  kv SYNK_ANDROID_PACKAGE "${SYNK_ANDROID_PACKAGE:-dev.synk.synk}"
  kv SYNK_ANDROID_CERT_SHA256 "${SYNK_ANDROID_CERT_SHA256:-}"
  kv SYNK_RUN_MIGRATIONS true
  kv SYNK_REQUIRE_APPROVAL "$approval"
  if [ -n "${SYNK_ADMIN_PASSWORD:-}" ]; then kv SYNK_ADMIN_PASSWORD "$SYNK_ADMIN_PASSWORD"; fi
  kv SYNK_HOLD_STORAGE "$hold_storage"
  if [ "$hold_storage" = fs ]; then
    kv SYNK_HOLDS_DIR "$holds_dir"
  else
    kv SYNK_S3_ENDPOINT "$SYNK_S3_ENDPOINT"
    kv SYNK_S3_REGION "${SYNK_S3_REGION:-us-east-1}"
    kv SYNK_S3_BUCKET "$SYNK_S3_BUCKET"
    kv SYNK_S3_ACCESS_KEY_ID "$SYNK_S3_ACCESS_KEY_ID"
    kv SYNK_S3_SECRET_ACCESS_KEY "$SYNK_S3_SECRET_ACCESS_KEY"
    kv SYNK_S3_PATH_STYLE "${SYNK_S3_PATH_STYLE:-true}"
    kv SYNK_S3_PREFIX "${SYNK_S3_PREFIX:-holds}"
    kv SYNK_S3_ALLOW_HTTP false
  fi
  if [ -n "${SYNK_FCM_PROJECT_ID:-}" ]; then
    kv SYNK_FCM_PROJECT_ID "$SYNK_FCM_PROJECT_ID"
    kv SYNK_FCM_CREDENTIALS_PATH /run/synk/fcm/service-account.json
  fi
  kv SYNK_LOG "${SYNK_LOG:-info}"
  kv SYNK_LOG_FORMAT json
  if [ -n "${SYNK_SERVER_ENV_EXTRA:-}" ]; then
    echo "# SYNK_SERVER_ENV_EXTRA"
    while IFS= read -r line || [ -n "$line" ]; do
      line="${line%$'\r'}"
      [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]] && continue
      printf '%s\n' "$line"
    done <<< "$SYNK_SERVER_ENV_EXTRA"
  fi
}

# --- SSH ---------------------------------------------------------------------------

work=""
cleanup() { if [ -n "$work" ] && [ -d "$work" ]; then rm -rf -- "$work"; fi; }
trap cleanup EXIT

setup_ssh() {
  work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/synk-deploy.XXXXXX")"
  [[ "$work" != *[[:space:]]* ]] || die "temporary directory path contains spaces"
  (
    umask 077
    printf '%s\n' "$SERVER_KNOWN_HOSTS" > "$work/known_hosts"
    printf '%s\n' "$DEPLOY_SSH_KEY" > "$work/deploy_key"
    if [ -n "${SERVER_ROOT_SSH_KEY:-}" ]; then printf '%s\n' "$SERVER_ROOT_SSH_KEY" > "$work/root_key"; fi
  )
  ssh-keygen -y -f "$work/deploy_key" > "$work/deploy.pub" 2> /dev/null \
    || die "DEPLOY_SSH_KEY is not an OpenSSH private key without a passphrase"
  if [ -f "$work/root_key" ]; then
    ssh-keygen -y -f "$work/root_key" > /dev/null 2>&1 \
      || die "SERVER_ROOT_SSH_KEY is not an OpenSSH private key without a passphrase"
  fi
  ssh-keygen -F "$host" -f "$work/known_hosts" > /dev/null \
    || die "SERVER_KNOWN_HOSTS has no line for '$host' (ssh-keyscan -t ed25519 $host; domain.env)"
  # Host key pinned (never StrictHostKeyChecking=no); no user ssh config.
  ssh_base="ssh -F /dev/null -o UserKnownHostsFile=$work/known_hosts -o StrictHostKeyChecking=yes -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 -o LogLevel=ERROR"
  ssh_deploy="$ssh_base -i $work/deploy_key -o IdentitiesOnly=yes -o BatchMode=yes -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no"
}

# shellcheck disable=SC2086 # $ssh_deploy / $ssh_base are option lists without spaces in values
deploy_ssh() { $ssh_deploy "$DEPLOY_USER@$host" "$@"; }

have_root_credentials() { [ -n "${SERVER_ROOT_SSH_KEY:-}" ] || [ -n "${SERVER_ROOT_PASSWORD:-}" ]; }

# Root (or a passwordless-sudo user named by SERVER_ROOT_USER), by key or password.
# shellcheck disable=SC2086
root_ssh() {
  local cmd="$1"
  if [ "$root_user" != root ]; then cmd="sudo -n bash -c $(printf '%q' "$cmd")"; fi
  if [ -n "${SERVER_ROOT_SSH_KEY:-}" ]; then
    $ssh_base -i "$work/root_key" -o IdentitiesOnly=yes -o BatchMode=yes \
      -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no \
      "$root_user@$host" "$cmd"
  else
    if ! command -v sshpass > /dev/null; then
      if ! { sudo apt-get -qq update > /dev/null && sudo apt-get -y -qq install sshpass > /dev/null; }; then
        die "sshpass is not installed and could not be installed"
      fi
    fi
    SSHPASS="$SERVER_ROOT_PASSWORD" sshpass -e $ssh_base -o PubkeyAuthentication=no \
      -o PreferredAuthentications=password,keyboard-interactive -o NumberOfPasswordPrompts=1 \
      "$root_user@$host" "$cmd"
  fi
}

# Runs server-bootstrap.sh STEP (provision | harden) as root on the VM. The script,
# site-user-setup.sh, and the public keys travel as a tar stream on stdin; $d below is
# expanded by the VM's shell, not this one.
# shellcheck disable=SC2016
run_bootstrap() {
  local step="$1" bundle="$work/bundle-$1" opts=""
  mkdir -p "$bundle"
  cp "$here/server-bootstrap.sh" "$here/site-user-setup.sh" "$work/deploy.pub" "$bundle/"
  if [ "$step" = provision ]; then
    opts=' --deploy-key "$d/deploy.pub"'
    if [ -n "${SERVER_ADMIN_SSH_KEYS:-}" ]; then
      printf '%s\n' "$SERVER_ADMIN_SSH_KEYS" > "$bundle/admin.pub"
      opts+=' --admin-keys "$d/admin.pub"'
    fi
    if [ -n "${SITE_SSH_PUBLIC_KEY:-}" ]; then
      printf '%s\n' "$SITE_SSH_PUBLIC_KEY" > "$bundle/site.pub"
      opts+=' --site-key "$d/site.pub"'
    fi
  fi
  local holds="${SYNK_HOLDS_DIR:-/srv/synk-holds}"
  [[ "$holds" =~ ^/[A-Za-z0-9._/-]+$ ]] || die "Variable SYNK_HOLDS_DIR must be a plain absolute path"
  local remote='d="$(mktemp -d)" && trap '\''rm -rf "$d"'\'' EXIT && tar --no-same-owner -xzf - -C "$d"'
  remote+=" && SYNK_HOLDS_DIR=$holds bash \"\$d/server-bootstrap.sh\" $step$opts"
  tar -C "$bundle" -czf - . | root_ssh "$remote"
}

# --- commands ----------------------------------------------------------------------

out() { if [ -n "${GITHUB_OUTPUT:-}" ]; then printf '%s=%s\n' "$1" "$2" >> "$GITHUB_OUTPUT"; fi; echo "$1=$2"; }

cmd_config() {
  if [ -z "${SERVER_HOST:-}" ]; then
    notice "Server deploy not configured (no SERVER_HOST variable in the 'production' environment); skipping. See domain.env and deploy/RUNBOOK.md \"Deploying with GitHub Actions\"."
    out configured false
    return 0
  fi
  check_settings
  # What to build: the workflow's own commit, or a release tag (rollback / release.yml).
  local ref="${INPUT_REF:-}" tag
  if [ -n "$ref" ]; then
    [[ "${ref#v}" =~ $semver_re && "$ref" == v* ]] || die "ref must be a release tag vX.Y.Z (got '$ref')"
    tag="${ref#v}"
  else
    ref="${GITHUB_SHA:?GITHUB_SHA is not set}"
    tag="sha-${ref:0:12}"
  fi
  if [ -n "${INPUT_VERSION:-}" ]; then
    [[ "$INPUT_VERSION" =~ $semver_re ]] || die "version must be x.y.z (got '$INPUT_VERSION')"
    tag="$INPUT_VERSION"
  fi
  out configured true
  out arch "$arch"
  out ref "$ref"
  out tag "$tag"
}

cmd_access() {
  local requested="${1:-false}"
  check_ssh_settings
  setup_ssh
  # shellcheck disable=SC2016 # $1 is expanded by the inner bash
  timeout 20 bash -c 'exec 3<>"/dev/tcp/$1/22"' _ "$host" 2> /dev/null \
    || die "Cannot reach $host on TCP 22 (VM off, wrong SERVER_HOST, or a firewall in front of it)."
  if deploy_ssh true 2> "$work/deploy.err"; then
    if [ "$requested" = true ]; then
      notice "deploy@$host already works: the root bootstrap is skipped (root SSH login is off after the first bootstrap). Delete the SERVER_ROOT_PASSWORD secret if it is still set."
    else
      echo "deploy@$host: login OK"
    fi
    return 0
  fi
  echo "deploy@$host: login failed ($(tr '\n' ' ' < "$work/deploy.err"))"
  if ! have_root_credentials; then
    die "Cannot log in as deploy@$host with DEPLOY_SSH_KEY, and no SERVER_ROOT_PASSWORD or SERVER_ROOT_SSH_KEY secret is set to bootstrap it. New server: add the root password secret and run Deploy with bootstrap=true. Existing server: check DEPLOY_SSH_KEY and SERVER_KNOWN_HOSTS."
  fi
  log "bootstrap: logging in as $root_user"
  root_ssh true \
    || die "Root login to $host failed. Wrong SERVER_ROOT_PASSWORD/SERVER_ROOT_SSH_KEY, or the server was already hardened (root SSH login is off after the first bootstrap): then fix DEPLOY_SSH_KEY or SERVER_KNOWN_HOSTS instead."
  log "bootstrap: provision (packages, firewall, deploy user, directories)"
  run_bootstrap provision
  log "bootstrap: check the deploy login before touching sshd"
  local i ok=false
  for i in 1 2 3 4 5; do
    if deploy_ssh true; then ok=true; break; fi
    sleep $((i * 2))
  done
  $ok || die "deploy@$host still cannot log in after provisioning. sshd was NOT hardened (root login still works); fix the cause and re-run."
  log "bootstrap: harden sshd (no root login, no passwords)"
  run_bootstrap harden
  sleep 2
  deploy_ssh true || die "deploy login failed right after hardening sshd; use the Vultr web console to inspect /etc/ssh/sshd_config.d/10-synk-hardening.conf"
  if root_ssh true > /dev/null 2>&1; then
    die "$root_user can still log in over SSH after hardening; inspect sshd's configuration (sshd -T)"
  fi
  echo "root login refused: OK"
  notice "Bootstrap complete: $host now accepts SSH keys only, and only deploy (and synk-site) can log in. Delete the SERVER_ROOT_PASSWORD secret now (gh secret delete SERVER_ROOT_PASSWORD --env production)."
}

cmd_deploy() {
  local image="${1:?usage: ci-deploy.sh deploy IMAGE TAG}" tag="${2:?usage: ci-deploy.sh deploy IMAGE TAG}"
  [[ "$tag" =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$ ]] || die "invalid image tag '$tag'"
  [[ "$image" =~ ^ghcr\.io/[a-z0-9._/-]+@sha256:[0-9a-f]{64}$ ]] || die "invalid image reference '$image' (want ghcr.io/...@sha256:<64 hex>)"
  [ -n "${GHCR_TOKEN:-}" ] && [ -n "${GHCR_USER:-}" ] || die "GHCR_TOKEN and GHCR_USER are required to pull the image"
  local src="${DEPLOY_SRC:-$here/..}"
  [ -f "$src/docker-compose.yml" ] || die "$src has no docker-compose.yml"
  check_settings
  setup_ssh
  deploy_ssh true || die "Cannot log in as deploy@$host; run Deploy with bootstrap=true (domain.env, 'How to apply')."

  ( umask 077; render_env "$tag" > "$work/env" )

  log "copy deploy/ to $REMOTE_DIR"
  # .env, backups/, and secrets/ live only on the VM; excluded paths are never deleted.
  rsync -rlpt --chmod=go-w --delete \
    --exclude=/.env --exclude=/.env.new --exclude=/backups/ --exclude=/secrets/ \
    --exclude=/local/ --exclude=/docker-compose.local.yml \
    -e "$ssh_deploy" "$src/" "$DEPLOY_USER@$host:$REMOTE_DIR/"

  log "write $REMOTE_DIR/.env (mode 600)"
  deploy_ssh "umask 077 && cat > $REMOTE_DIR/.env.new && chmod 600 $REMOTE_DIR/.env.new && mv -f $REMOTE_DIR/.env.new $REMOTE_DIR/.env" < "$work/env"

  log "pull $image as synk-server:$tag"
  # The job token goes over SSH stdin (never an argument, never a file on the runner);
  # pull-image.sh logs in, pulls with a time limit, and logs out again even on failure.
  # shellcheck disable=SC2086 # $ssh_deploy is an option list
  printf '%s\n' "$GHCR_TOKEN" \
    | timeout 900 $ssh_deploy "$DEPLOY_USER@$host" "bash $REMOTE_DIR/scripts/pull-image.sh '$image' '$GHCR_USER' '$tag'" \
    || die "pulling $image on $host failed or timed out"

  # Directories the server container (uid 10001) writes or reads; created through
  # Docker because deploy has no sudo. Idempotent.
  local dirs="-v $REMOTE_DIR/secrets/fcm:/fcm"
  if [ "$hold_storage" = fs ]; then dirs+=" -v $holds_dir:/holds"; fi
  # shellcheck disable=SC2016
  deploy_ssh "timeout 120 docker run --rm --network none --user 0:0 --entrypoint /bin/sh $dirs synk-server:$tag -c 'for d in /fcm /holds; do [ -d \$d ] || continue; chown $SERVER_UID:$SERVER_UID \$d; chmod 700 \$d; done'"

  if [ -n "${SYNK_FCM_SERVICE_ACCOUNT_JSON:-}" ]; then
    log "write the FCM service-account key (uid $SERVER_UID, mode 600)"
    ( umask 077; printf '%s\n' "$SYNK_FCM_SERVICE_ACCOUNT_JSON" > "$work/fcm.json" )
    deploy_ssh "timeout 120 docker run --rm -i --network none --user $SERVER_UID:$SERVER_UID --entrypoint /bin/sh -v $REMOTE_DIR/secrets/fcm:/fcm synk-server:$tag -c 'umask 077 && cat > /fcm/.service-account.json.new && mv -f /fcm/.service-account.json.new /fcm/service-account.json'" < "$work/fcm.json"
  fi

  log "docker compose up"
  # SYNK_COMPOSE_WAIT_SECS: how long to wait for every container to be healthy.
  local wait_secs="${SYNK_COMPOSE_WAIT_SECS:-900}"
  [[ "$wait_secs" =~ ^[0-9]+$ ]] || die "SYNK_COMPOSE_WAIT_SECS must be a number of seconds"
  if ! deploy_ssh "timeout $((wait_secs + 300)) bash -s -- $tag $wait_secs" << 'REMOTE'; then
set -euo pipefail
tag="$1"
wait_secs="$2"
cd /opt/synk/deploy
docker compose config --quiet
timeout 600 docker compose pull --quiet postgres caddy cert-sync
# Waits until every container is healthy (the first start also waits for the relay
# certificate, so DNS must already point here).
docker compose up -d --no-build --remove-orphans --wait --wait-timeout "$wait_secs"
# `up` does not restart Caddy when only the mounted Caddyfile changed: reload it so the
# new config applies. A Caddy that `up` just (re)created already read it, so a missing
# container is only reported; a failed reload (bad Caddyfile) fails the deploy.
if [ -n "$(docker compose ps -q --status running caddy)" ]; then
  timeout 60 docker compose exec -T caddy caddy reload --config /etc/caddy/Caddyfile
else
  echo "caddy is not running; skipping the config reload"
fi
docker compose ps
# Keep the three newest server images (rollback), drop older ones and dangling layers.
docker image ls synk-server --format '{{.CreatedAt}}|{{.Tag}}' | sort -r | awk -F'|' 'NR > 3 {print $2}' \
  | while read -r old; do
      if [ "$old" != "$tag" ]; then docker image rm "synk-server:$old" > /dev/null || true; fi
    done
docker image prune -f > /dev/null
REMOTE
    deploy_ssh "cd $REMOTE_DIR && docker compose ps -a; docker compose logs --no-color --tail 80 synk-server caddy cert-sync postgres" || true
    die "docker compose up failed on $host (logs above)"
  fi
  notice "Deployed synk-server:$tag to $host."
}

cmd_health() {
  domain="${SYNK_DOMAIN:?SYNK_DOMAIN is not set}"
  local url="https://api.$domain/healthz" i
  for i in $(seq 1 30); do
    if curl -fsS --max-time 10 -o /dev/null "$url"; then
      echo "$url: OK"
      return 0
    fi
    echo "waiting for $url ($i/30)"
    sleep 10
  done
  die "$url did not answer 200 within 5 minutes"
}

case "${1:-}" in
  config) shift; cmd_config "$@" ;;
  access) shift; cmd_access "$@" ;;
  deploy) shift; cmd_deploy "$@" ;;
  health) shift; cmd_health "$@" ;;
  *) echo "usage: $0 config | access [true|false] | deploy ARCHIVE TAG | health" >&2; exit 2 ;;
esac
