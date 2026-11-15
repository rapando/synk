#!/usr/bin/env bash
# Create (or update) the restricted account GitHub Actions uses to upload the download
# site (deploy/RUNBOOK.md "Download site"). Idempotent; run as root on the server:
#
#   sudo deploy/scripts/site-user-setup.sh 'ssh-ed25519 AAAA... synk-site-deploy'
#   sudo deploy/scripts/site-user-setup.sh /path/to/synk-site-deploy.pub
#
# Result:
#   - system user synk-site (no password; its shell only ever runs the forced command)
#   - /srv/synk-site and /srv/synk-site/downloads owned by synk-site, mode 755
#   - ~synk-site/.ssh/authorized_keys (root-owned) holding exactly this one key, with
#     `restrict` (no port/agent/X11 forwarding, no pty, no ~/.ssh/rc) and forced to
#     `rrsync -munge /srv/synk-site`: rsync confined to that directory, symlinks munged
#   - /etc/ssh/sshd_config.d/20-synk-site.conf: the same restrictions enforced by sshd
#     (ForceCommand, public key only, no forwarding, no tty)
#
# rrsync ships in Ubuntu 24.04's rsync package (/usr/bin/rrsync, rsync 3.2.7) and needs
# python3. Its options there: -ro, -wo, -munge, -no-del, -no-lock. -wo (write-only) is
# NOT used: deploys read downloads/manifest.json and list downloads/ back (everything
# under /srv/synk-site is public on the website anyway), and prune old versions.
set -euo pipefail

SITE_USER="${SITE_USER:-synk-site}"
SITE_DIR="${SITE_DIR:-/srv/synk-site}"
SITE_HOME="${SITE_HOME:-/var/lib/synk-site}"
RRSYNC=/usr/bin/rrsync
SSHD_DROPIN=/etc/ssh/sshd_config.d/20-synk-site.conf

die() { echo "error: $*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo)"
[ $# -eq 1 ] || die "usage: $0 '<ssh public key>' | <public key file>"
if [ -f "$1" ]; then key="$(cat -- "$1")"; else key="$1"; fi
key="$(printf '%s\n' "$key" | grep -v '^[[:space:]]*$' || true)"
[ "$(printf '%s\n' "$key" | wc -l)" -eq 1 ] || die "give exactly one public key line"
case "$key" in
  ssh-ed25519\ * | ecdsa-sha2-*\ * | ssh-rsa\ * | sk-ssh-ed25519@openssh.com\ *) ;;
  *) die "not an OpenSSH public key line (ssh-ed25519 AAAA... comment)" ;;
esac
printf '%s\n' "$key" | ssh-keygen -l -f - > /dev/null || die "ssh-keygen cannot read that public key"
[[ "$SITE_DIR" =~ ^/[A-Za-z0-9._/-]+$ ]] || die "SITE_DIR must be a plain absolute path"

# 1. rsync + rrsync (+ python3, which rrsync runs on).
if [ ! -x "$RRSYNC" ] || ! command -v python3 > /dev/null; then
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq rsync python3
fi
[ -x "$RRSYNC" ] || die "$RRSYNC not found after installing rsync"

# 2. The user: a system account with no password. Its shell must be a real shell,
# because sshd runs the forced command through it; the forced command (both in
# authorized_keys and sshd's ForceCommand) means it can never get an interactive shell.
if ! id -u "$SITE_USER" > /dev/null 2>&1; then
  useradd --system --user-group --home-dir "$SITE_HOME" --create-home \
    --shell /bin/sh --comment "Synk download site uploads" "$SITE_USER"
fi
passwd -l "$SITE_USER" > /dev/null 2>&1 || true

# 3. The site directory (Docker may already have created it, root-owned, on first start).
install -d -m 755 -o "$SITE_USER" -g "$SITE_USER" "$SITE_DIR" "$SITE_DIR/downloads"

# 4. authorized_keys: exactly this key, root-owned so the account cannot change it.
home="$(getent passwd "$SITE_USER" | cut -d: -f6)"
[ -n "$home" ] && [ -d "$home" ] || die "no home directory for $SITE_USER"
install -d -m 755 -o root -g root "$home/.ssh"
tmp="$(mktemp "$home/.ssh/authorized_keys.XXXXXX")"
printf 'restrict,command="%s -munge %s" %s\n' "$RRSYNC" "$SITE_DIR" "$key" > "$tmp"
chown root:root "$tmp"
chmod 644 "$tmp"
mv -f "$tmp" "$home/.ssh/authorized_keys"

# 5. sshd: enforce the same for this user whatever authorized_keys says.
new_conf="$(mktemp)"
cat > "$new_conf" << EOF
# Written by deploy/scripts/site-user-setup.sh: the download-site upload account.
Match User $SITE_USER
    ForceCommand $RRSYNC -munge $SITE_DIR
    AuthenticationMethods publickey
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    AllowTcpForwarding no
    AllowStreamLocalForwarding no
    AllowAgentForwarding no
    X11Forwarding no
    PermitTunnel no
    PermitTTY no
    PermitUserRC no
EOF
if [ -f "$SSHD_DROPIN" ] && cmp -s "$new_conf" "$SSHD_DROPIN"; then
  rm -f "$new_conf"
else
  backup=""
  if [ -f "$SSHD_DROPIN" ]; then
    backup="$(mktemp)"
    cp "$SSHD_DROPIN" "$backup"
  fi
  install -m 644 -o root -g root "$new_conf" "$SSHD_DROPIN"
  rm -f "$new_conf"
  if ! sshd -t; then
    if [ -n "$backup" ]; then mv -f "$backup" "$SSHD_DROPIN"; else rm -f "$SSHD_DROPIN"; fi
    die "sshd rejected $SSHD_DROPIN; restored the previous configuration"
  fi
  if [ -n "$backup" ]; then rm -f "$backup"; fi
  if command -v systemctl > /dev/null && systemctl is-active --quiet ssh 2> /dev/null; then
    systemctl reload ssh
  fi
fi

fingerprint="$(printf '%s\n' "$key" | ssh-keygen -l -f - | awk '{print $2}')"
echo "OK: $SITE_USER may rsync into $SITE_DIR only (key $fingerprint)."
echo "Host key line for SITE_KNOWN_HOSTS (check its fingerprint with: ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub):"
echo "  <host> $(cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub)"
