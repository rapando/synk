#!/usr/bin/env bash
# One-time root setup of the production VM (Ubuntu 24.04), run by GitHub Actions
# (.github/workflows/deploy.yml through deploy/scripts/ci-deploy.sh) over a root SSH
# login, or by hand as root. Idempotent: every step checks before it changes anything.
#
#   server-bootstrap.sh provision --deploy-key FILE [--admin-keys FILE] [--site-key FILE]
#   server-bootstrap.sh harden
#
# provision:
#   - packages: Docker Engine + compose plugin from Docker's apt repository (signing
#     key fingerprint checked), ufw, fail2ban (sshd jail, systemd backend),
#     unattended-upgrades (daily security updates), rsync, cron
#   - firewall (ufw): deny incoming except 22/tcp, 80/tcp, 443/tcp, 7842/udp
#     (Docker-published ports bypass ufw; the compose file publishes only those three)
#   - user `deploy`: in group `docker`, no password, no sudo, SSH key only. Its
#     authorized_keys gets a managed block (lines outside it are kept): the CI key
#     (--deploy-key, with `restrict`: no pty, no forwarding) and the owner's own keys
#     (--admin-keys, optional, for interactive `ssh deploy@...`)
#   - /opt/synk/deploy (compose files, written by CI as deploy), its secrets/fcm
#     directory (uid 10001, the container user), the hold directory
#     (SYNK_HOLDS_DIR, default /srv/synk-holds, uid 10001, mode 700)
#   - the download-site account `synk-site` (site-user-setup.sh) when --site-key is given
#   - a 2 GB swap file when the VM has no swap; the daily database backup cron job
#   SSH itself is left as it was, so a failed step never locks anyone out.
#
# harden (only after CI has logged in as deploy with its key):
#   /etc/ssh/sshd_config.d/10-synk-hardening.conf: PermitRootLogin no,
#   PasswordAuthentication no, KbdInteractiveAuthentication no. Checked with
#   `sshd -t` and `sshd -T` (the effective values) before sshd is reloaded; restored
#   on failure.
set -euo pipefail
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export DEBIAN_FRONTEND=noninteractive

DEPLOY_USER="${DEPLOY_USER:-deploy}"
APP_DIR="${SYNK_APP_DIR:-/opt/synk}"
HOLDS_DIR="${SYNK_HOLDS_DIR:-/srv/synk-holds}"
SITE_DIR="${SYNK_SITE_DIR:-/srv/synk-site}"
SERVER_UID=10001 # synk-server's user in deploy/Dockerfile
HARDEN_CONF=/etc/ssh/sshd_config.d/10-synk-hardening.conf
# Docker's apt signing key (https://docs.docker.com/engine/install/ubuntu/).
DOCKER_KEY_FPR=9DC858229FC7DD38854AE2D88D81803C0EBFCD88
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

die() { echo "error: $*" >&2; exit 1; }
log() { echo "== $*"; }
warn() { echo "warning: $*" >&2; }
apt_get() { apt-get -o DPkg::Lock::Timeout=600 -y -qq "$@"; }
have_systemd() { [ -d /run/systemd/system ]; }

[ "$(id -u)" -eq 0 ] || die "run as root"
[[ "$DEPLOY_USER" =~ ^[a-z_][a-z0-9_-]*$ ]] || die "DEPLOY_USER is not a valid user name"
for d in "$APP_DIR" "$HOLDS_DIR" "$SITE_DIR"; do
  [[ "$d" =~ ^/[A-Za-z0-9._/-]+$ ]] || die "'$d' must be a plain absolute path"
done

# Prints the valid OpenSSH public key lines of FILE (blank lines and # comments
# dropped); dies on anything else.
read_keys() {
  local file="$1" line
  [ -f "$file" ] || die "no such key file: $file"
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]] && continue
    case "$line" in
      ssh-ed25519\ * | ecdsa-sha2-*\ * | ssh-rsa\ * | sk-ssh-ed25519@openssh.com\ * | sk-ecdsa-sha2-*\ *) ;;
      *) die "$file: not an OpenSSH public key line" ;;
    esac
    printf '%s\n' "$line" | ssh-keygen -l -f - > /dev/null 2>&1 || die "$file: ssh-keygen cannot read a key"
    printf '%s\n' "$line"
  done < "$file"
}

provision() {
  local deploy_key_file="" admin_keys_file="" site_key_file=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --deploy-key) deploy_key_file="${2:?}"; shift 2 ;;
      --admin-keys) admin_keys_file="${2:?}"; shift 2 ;;
      --site-key) site_key_file="${2:?}"; shift 2 ;;
      *) die "unknown option $1" ;;
    esac
  done
  [ -n "$deploy_key_file" ] || die "--deploy-key is required"
  local deploy_key admin_keys=""
  deploy_key="$(read_keys "$deploy_key_file")"
  [ "$(printf '%s\n' "$deploy_key" | grep -c .)" -eq 1 ] || die "--deploy-key must hold exactly one key"
  if [ -n "$admin_keys_file" ]; then admin_keys="$(read_keys "$admin_keys_file")"; fi

  # shellcheck disable=SC1091 # the VM's own file
  . /etc/os-release
  [ "${ID:-}" = ubuntu ] || die "expected Ubuntu, found ${ID:-unknown}"
  [ "${VERSION_ID:-}" = 24.04 ] || warn "tested on Ubuntu 24.04, this is ${VERSION_ID:-unknown}"
  if command -v cloud-init > /dev/null; then
    log "waiting for cloud-init to finish"
    cloud-init status --wait > /dev/null 2>&1 || true
  fi

  log "packages"
  apt_get update
  apt_get install ca-certificates curl gnupg rsync python3 python3-systemd cron \
    ufw fail2ban unattended-upgrades openssh-server

  log "Docker Engine from Docker's apt repository"
  if [ ! -s /etc/apt/keyrings/docker.asc ]; then
    local key_tmp
    key_tmp="$(mktemp)"
    curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o "$key_tmp"
    gpg --show-keys --with-colons "$key_tmp" 2> /dev/null | awk -F: '$1 == "fpr" {print $10}' \
      | grep -qx "$DOCKER_KEY_FPR" || { rm -f "$key_tmp"; die "Docker's apt key does not have fingerprint $DOCKER_KEY_FPR"; }
    install -d -m 755 /etc/apt/keyrings
    install -m 644 "$key_tmp" /etc/apt/keyrings/docker.asc
    rm -f "$key_tmp"
  fi
  cat > /etc/apt/sources.list.d/docker.sources << EOF
Types: deb
URIs: https://download.docker.com/linux/ubuntu
Suites: ${UBUNTU_CODENAME:-$VERSION_CODENAME}
Components: stable
Signed-By: /etc/apt/keyrings/docker.asc
EOF
  apt_get update
  apt_get install docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
  if have_systemd; then systemctl enable --now docker > /dev/null; fi

  log "TCP congestion control: load BBR now and at every boot (docker-compose.yml sysctls)"
  echo tcp_bbr > /etc/modules-load.d/synk-bbr.conf
  modprobe tcp_bbr || log "tcp_bbr not available: set SYNK_TCP_CONGESTION=cubic in deploy/.env"

  log "automatic security updates"
  cat > /etc/apt/apt.conf.d/20auto-upgrades << 'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
EOF

  log "user $DEPLOY_USER (docker group, no password, no sudo, SSH key only)"
  if ! id -u "$DEPLOY_USER" > /dev/null 2>&1; then
    useradd --create-home --user-group --shell /bin/bash --comment "Synk deploys" "$DEPLOY_USER"
    # '*': no password can ever match (key-only); unlike '!' it is not "locked",
    # which sshd would refuse even for keys when PAM is off.
    usermod -p '*' "$DEPLOY_USER"
  fi
  usermod -aG docker "$DEPLOY_USER"
  local home ak tmp
  home="$(getent passwd "$DEPLOY_USER" | cut -d: -f6)"
  [ -n "$home" ] && [ -d "$home" ] || die "no home directory for $DEPLOY_USER"
  install -d -m 700 -o "$DEPLOY_USER" -g "$DEPLOY_USER" "$home/.ssh"
  ak="$home/.ssh/authorized_keys"
  tmp="$(mktemp)"
  if [ -f "$ak" ]; then
    awk '/^# BEGIN synk-managed/ {skip = 1; next} /^# END synk-managed/ {skip = 0; next} !skip' "$ak" > "$tmp"
  fi
  {
    echo "# BEGIN synk-managed (deploy/scripts/server-bootstrap.sh replaces this block)"
    printf 'restrict %s\n' "$deploy_key"
    if [ -n "$admin_keys" ]; then printf '%s\n' "$admin_keys"; fi
    echo "# END synk-managed"
  } >> "$tmp"
  install -m 600 -o "$DEPLOY_USER" -g "$DEPLOY_USER" "$tmp" "$ak"
  rm -f "$tmp"

  log "directories"
  install -d -m 755 -o "$DEPLOY_USER" -g "$DEPLOY_USER" "$APP_DIR" "$APP_DIR/deploy" "$APP_DIR/deploy/secrets"
  # Push key (optional): written by CI through a container running as uid 10001.
  install -d -m 700 -o "$SERVER_UID" -g "$SERVER_UID" "$APP_DIR/deploy/secrets/fcm"
  install -d -m 700 -o "$SERVER_UID" -g "$SERVER_UID" "$HOLDS_DIR"
  chown "$SERVER_UID:$SERVER_UID" "$HOLDS_DIR"
  chmod 700 "$HOLDS_DIR"

  if [ -n "$site_key_file" ]; then
    log "download-site account"
    SITE_DIR="$SITE_DIR" bash "$here/site-user-setup.sh" "$site_key_file"
  fi

  log "firewall (ufw)"
  ufw default deny incoming > /dev/null
  ufw default allow outgoing > /dev/null
  ufw allow 22/tcp > /dev/null
  ufw allow 80/tcp > /dev/null
  ufw allow 443/tcp > /dev/null
  ufw allow 7842/udp > /dev/null
  ufw --force enable > /dev/null
  ufw status verbose

  log "fail2ban (sshd)"
  install -d -m 755 /etc/fail2ban/jail.d
  cat > /etc/fail2ban/jail.d/synk-sshd.local << 'EOF'
# Written by deploy/scripts/server-bootstrap.sh.
[sshd]
enabled = true
backend = systemd
maxretry = 5
findtime = 10m
bantime = 1h
EOF
  if have_systemd; then
    systemctl enable fail2ban > /dev/null 2>&1 || true
    systemctl restart fail2ban || warn "fail2ban did not start (journalctl -u fail2ban)"
  fi

  log "swap"
  if [ -z "$(swapon --noheadings --show 2> /dev/null)" ] && [ ! -e /swapfile ]; then
    if fallocate -l 2G /swapfile && chmod 600 /swapfile && mkswap /swapfile > /dev/null && swapon /swapfile; then
      grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
    else
      rm -f /swapfile
      warn "could not add a swap file"
    fi
  fi

  log "daily database backup (03:15 UTC, as $DEPLOY_USER)"
  touch /var/log/synk-backup.log
  chown "$DEPLOY_USER:$DEPLOY_USER" /var/log/synk-backup.log
  chmod 640 /var/log/synk-backup.log
  local backup="$APP_DIR/deploy/scripts/backup-db.sh"
  if ! crontab -u "$DEPLOY_USER" -l 2> /dev/null | grep -qF "$backup"; then
    { crontab -u "$DEPLOY_USER" -l 2> /dev/null || true
      echo "15 3 * * * $backup >>/var/log/synk-backup.log 2>&1"
    } | crontab -u "$DEPLOY_USER" -
  fi

  echo "OK: provisioned. Next: check that $DEPLOY_USER can log in with its key, then run: server-bootstrap.sh harden"
}

harden() {
  [ $# -eq 0 ] || die "harden takes no arguments"
  local new backup=""
  new="$(mktemp)"
  cat > "$new" << 'EOF'
# Written by deploy/scripts/server-bootstrap.sh: keys only, no root login.
# Sorted before 50-cloud-init.conf, so these values win (sshd keeps the first one).
PermitRootLogin no
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
EOF
  if [ -f "$HARDEN_CONF" ] && cmp -s "$new" "$HARDEN_CONF"; then
    rm -f "$new"
  else
    if [ -f "$HARDEN_CONF" ]; then backup="$(mktemp)"; cp "$HARDEN_CONF" "$backup"; fi
    install -m 644 -o root -g root "$new" "$HARDEN_CONF"
    rm -f "$new"
  fi
  install -d -m 755 /run/sshd
  restore() {
    if [ -n "$backup" ]; then mv -f "$backup" "$HARDEN_CONF"; else rm -f "$HARDEN_CONF"; fi
  }
  if ! sshd -t; then restore; die "sshd rejected $HARDEN_CONF; restored the previous configuration"; fi
  local effective
  effective="$(sshd -T 2> /dev/null)"
  local want
  for want in "permitrootlogin no" "passwordauthentication no" "kbdinteractiveauthentication no"; do
    if ! grep -qx "$want" <<< "$effective"; then
      restore
      die "sshd's effective configuration lacks '$want' (another file sets it first?)"
    fi
  done
  if [ -n "$backup" ]; then rm -f "$backup"; fi
  if have_systemd; then
    systemctl reload ssh 2> /dev/null || systemctl reload sshd 2> /dev/null \
      || die "could not reload sshd"
  elif [ -s /run/sshd.pid ]; then
    kill -HUP "$(cat /run/sshd.pid)"
  else
    die "could not reload sshd (no systemd, no /run/sshd.pid)"
  fi
  echo "OK: sshd allows keys only; root cannot log in over SSH."
}

cmd="${1:-}"
shift || true
case "$cmd" in
  provision) provision "$@" ;;
  harden) harden "$@" ;;
  *) die "usage: $0 provision --deploy-key FILE [--admin-keys FILE] [--site-key FILE] | harden" ;;
esac
