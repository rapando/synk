# Synk deployment runbook (Vultr, one VM)

This runbook takes you from "no server" to a running Synk server, and covers day-2
work: backups, upgrades, monitoring, and costs. Commands are copy-paste ready. Lines
starting with `$` run on your Mac; lines starting with `vm$` run on the server as the
`deploy` user. Replace `example.com` with your domain everywhere.

**Recommended path: GitHub Actions (§20).** Once the GitHub variables and secrets in
`domain.env` are set, the Deploy workflow bootstraps a fresh Vultr VM (users,
firewall, Docker, SSH hardening) and deploys every release and every change to
`deploy/` or `server/` on `main`. §1, §2, and §5a-§6 still explain the choices behind
its settings; §8-§17 (migrations, backups, logs, monitoring, costs) apply to both
paths. The manual steps in §3-§7, §11, and §12 remain as the fallback when GitHub
Actions is unavailable.

## 0. What gets deployed

One Vultr VM runs everything with Docker Compose (`deploy/docker-compose.yml`):

| Container | Job | Reachable from the internet |
|---|---|---|
| `caddy` | TLS (automatic Let's Encrypt certificates), reverse proxy, invite page, download page (§19) | TCP 80, TCP 443 |
| `synk-server` | API + `/v1/events` WebSocket (8080), iroh relay (3340), QUIC address discovery | UDP 7842 only (8080/3340 only through Caddy) |
| `postgres` | PostgreSQL 17: usernames, device keys, contacts, invites, hold metadata | no |
| `cert-sync` | Copies Caddy's `relay.<domain>` certificate to `synk-server` for QUIC (see below) | no (no network at all) |
| `s3local` + `s3local-init` | Optional (`--profile s3local`): self-hosted S3 store when object storage is unavailable | no |

Hostnames (all on one IPv4 address):

| Host | Serves |
|---|---|
| `api.example.com` | the API and `/v1/events` |
| `relay.example.com` | the iroh relay (WebSocket) over HTTPS; QUIC address discovery on UDP 7842; `http://relay.example.com/generate_204` over plain HTTP (no redirect) |
| `example.com` | the download page `https://example.com/` (§19), invite links `https://example.com/i/<token>`, and `/.well-known/assetlinks.json` |

**Why `api.` and not the apex for the API:** the apex then serves only static pages
for people (invite links, App Links), with its own rules: it writes no access log (so
invite tokens in `/i/<token>` never land on disk) and could later move to a static host
or CDN without touching the app's API URL. The API host keeps normal access logs (its
paths never contain secrets; Caddy redacts the `Authorization` header). The relay needs
its own host anyway: its QUIC certificate must match the relay URL's host, and the
relay serves its own `/`, `/healthz`, `/ping` (PROTOCOL.md §8.2).

**How the relay's QUIC listener gets a certificate (the tricky part).** Caddy obtains
and renews the certificate for `relay.example.com`. QUIC address discovery is UDP and
does not pass through Caddy, so `synk-server` needs the same certificate files.
Caddy stores them as root, mode 0600, next to every other key and its ACME account
key, so `synk-server` (uid 10001) does not read Caddy's volume. Instead the tiny
`cert-sync` container (no network, read-only) watches Caddy's data volume and copies
just that certificate and key into the shared `relay-cert` volume, owned by uid 10001
(key mode 0400), whenever they change (checked every 300 s; every 10 s until the first
certificate exists). `synk-server` mounts that volume read-only and re-reads the files
every `SYNK_RELAY_CERT_RELOAD_SECS` (3600 s), so a renewal is live within about an
hour with no restart. Let's Encrypt renews about 30 days before expiry, so that delay
is irrelevant. At first start, `synk-server` waits (compose `depends_on`) until
`cert-sync` has a certificate, which needs DNS to point at the VM.

## 1. Choose region and VM size

**Region.** Pick the Vultr location nearest your users. For East Africa that is
expected to be **Johannesburg** (unverified, see §17). Check before buying:

1. Johannesburg is offered for the VM plan you want.
2. Whether **Vultr Object Storage** is offered in Johannesburg. If not, use one of the
   alternatives in §6 (Block Storage + `fs`, or `s3local`), not a far-away bucket:
   every held byte would cross continents twice.
3. Latency from your users: from a phone or laptop in Nairobi/Kampala/Dar es Salaam,
   compare `ping` to Vultr's looking-glass hosts for Johannesburg and for Europe
   (e.g. Amsterdam/Frankfurt). Choose the lower one; undersea routes sometimes make
   Europe faster.

**Expected load (rough, replace with real numbers once you have users).**

- **Relay** (only when two devices cannot connect directly): every relayed byte comes
  in once and goes out once. Each client is capped at `SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC`
  = 8 MiB/s (about 67 Mbit/s). Five simultaneous relayed transfers at the cap are about
  340 Mbit/s in and out: CPU (Caddy's TLS) and the VM's network port, not disk, are the
  limits.
- **Holds** (receiver offline): each held byte is uploaded once and downloaded once
  (plus the VM <-> object storage hop with `s3`). Quotas: 5 GB per file and **20 GB held
  per sender** at once. Worst-case storage = (number of active senders) x 20 GB; for
  example 10 heavy senders = 200 GB. Typical use is far below that because holds are
  deleted on delivery and after 24 h.
- **Database**: tiny (kilobytes per user). **API**: light JSON.

Example month for 50 active users each sending 2 GB/day, 20 % relayed and 30 % held:
relayed 20 GB/day + held 30 GB/day of outbound traffic, about **1.5 TB/month egress**.

**Size.** Start with a **2 vCPU / 4 GB RAM / 80+ GB SSD** cloud compute VM (Regular or
High Performance, Ubuntu 24.04 LTS x64). Reasons: Caddy's TLS for several relayed
streams at 8 MiB/s wants 2 cores; 4 GB covers PostgreSQL (1 GB limit), synk-server
(1.5 GB limit), Caddy, and building the image on the VM (with the swap file from §3).
Check the plan's included bandwidth against your egress estimate (§16). Scale up
(Vultr resize) when CPU stays above ~70 % during transfers or monthly egress
approaches the included amount.

## 2. DNS records

Buy the domain first, then create these records at your DNS provider. Use a short TTL
(300 s) for the first week.

| Type | Name | Value |
|---|---|---|
| A | `example.com` (`@`) | the VM's IPv4 address |
| A | `api` | the VM's IPv4 address |
| A | `relay` | the VM's IPv4 address |
| CAA (optional) | `@` | `0 issue "letsencrypt.org"` and `0 issue "sectigo.com"` (ZeroSSL, Caddy's fallback issuer) |

**Do not add AAAA (IPv6) records for v1.** Docker without IPv6 enabled forwards IPv6
connections through a userland proxy that hides the client's address; per-IP rate
limits and QUIC address discovery would then see the proxy, not the client. Enabling
IPv6 properly (Docker `ipv6` + `ip6tables`) is a later task.

Check from your Mac before the first start:

    $ dig +short example.com api.example.com relay.example.com

All three must print the VM's IP. Let's Encrypt fails (and rate-limits you after a
few failures) if they do not.

## 3. Create and harden the VM

1. In the Vultr console: Deploy -> Cloud Compute, the region from §1, Ubuntu 24.04 LTS,
   the size from §1, add **your SSH public key**, enable automatic backups only if you
   want VM snapshots (not needed for Synk data, see §10), hostname `synk-1`.
2. **Vultr Firewall** (Network -> Firewall -> Add group, then link the VM). Inbound:

   | Protocol | Port | Source |
   |---|---|---|
   | TCP | 22 | your own IP address(es) only (`x.x.x.x/32`) |
   | TCP | 80 | anywhere (IPv4) |
   | TCP | 443 | anywhere (IPv4) |
   | UDP | 7842 | anywhere (IPv4) |
   | ICMP | - | anywhere (optional; helps diagnosis) |

   Everything else is dropped. This is the real perimeter: **Docker-published ports
   bypass `ufw`** (Docker writes its own iptables rules), so `ufw` below protects SSH
   and anything started outside Docker, but only the Vultr firewall and the compose
   file (which publishes only 80, 443, 7842/udp) decide what reaches the containers.
   Never add `ports:` for postgres, 8080, 3340, or s3local.

3. First login as root, create the deploy user, and lock SSH down:

       $ ssh root@VM_IP
       adduser --disabled-password --gecos "" deploy
       usermod -aG sudo deploy
       install -d -m 700 -o deploy -g deploy /home/deploy/.ssh
       cp /root/.ssh/authorized_keys /home/deploy/.ssh/ && chown deploy:deploy /home/deploy/.ssh/authorized_keys
       passwd deploy        # a strong password, used only for sudo
       cat >/etc/ssh/sshd_config.d/10-synk.conf <<'EOF'
       PermitRootLogin no
       PasswordAuthentication no
       KbdInteractiveAuthentication no
       PubkeyAuthentication yes
       EOF
       sshd -t && systemctl reload ssh

   In a **second terminal**, confirm `ssh deploy@VM_IP` works before closing the root
   session.

4. As `deploy`: updates, automatic security updates, firewall, swap, time:

       vm$ sudo apt update && sudo apt -y full-upgrade
       vm$ sudo apt -y install unattended-upgrades ufw fail2ban git
       vm$ sudo dpkg-reconfigure -plow unattended-upgrades      # answer Yes
       vm$ sudo ufw default deny incoming && sudo ufw default allow outgoing
       vm$ sudo ufw allow from YOUR_IP to any port 22 proto tcp
       vm$ sudo ufw allow 80/tcp && sudo ufw allow 443/tcp && sudo ufw allow 7842/udp
       vm$ sudo ufw enable
       vm$ sudo fallocate -l 4G /swapfile && sudo chmod 600 /swapfile
       vm$ sudo mkswap /swapfile && sudo swapon /swapfile
       vm$ echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab
       vm$ timedatectl          # "System clock synchronized: yes" (expiry needs a correct clock)

   Unattended upgrades install security fixes daily; reboot when
   `/var/run/reboot-required` exists (`sudo reboot` in a quiet hour; everything restarts
   by itself).

5. Install Docker Engine from Docker's repository (not Ubuntu's `docker.io`), following
   https://docs.docker.com/engine/install/ubuntu/ ("Install using the apt repository"),
   then:

       vm$ sudo usermod -aG docker deploy && exit      # log in again afterwards
       vm$ docker version && docker compose version     # Compose v2.24 or newer

   Membership in the `docker` group is root-equivalent: only `deploy` gets it.

## 4. Get the code onto the VM

The image is built on the VM from the repository. Either clone it (needs a read-only
deploy key if the repository is private) or copy it from your Mac:

    vm$ sudo install -d -o deploy -g deploy /opt/synk
    $ rsync -az --delete --exclude target --exclude app --exclude designs --exclude .git \
        ./ deploy@VM_IP:/opt/synk/

Record which commit you deployed (`git rev-parse --short HEAD` on your Mac); you need
it for rollbacks (§12).

## 5. Configure

    vm$ cd /opt/synk/deploy
    vm$ cp .env.example .env && chmod 600 .env
    vm$ openssl rand -hex 32            # use as SYNK_DB_PASSWORD
    vm$ nano .env

Set at least: `SYNK_DOMAIN`, `SYNK_ACME_EMAIL`, `SYNK_DB_PASSWORD`, and the hold storage
block (§6). Every variable is explained in `.env.example`; server variables match
`server/.env.example`. Variables in section 2 of the file are fixed by the compose file
and ignored if set. `.env` contains secrets: never copy it into the repository,
chat, or tickets.

### 5a. Push (FCM, optional)

Without it everything works, but an Android phone learns about a held file only when
Synk is opened (or already running). With it, the server sends one high-priority FCM
data message `{"t":"hold"}` (no names, ids, or sizes) to a receiver that has no open
event connection when a hold for it is ready, at most once per 30 s per device
(`SYNK_PUSH_MIN_INTERVAL_SECS`).

1. Firebase console -> Add project (free Spark plan is enough; Analytics not needed).
2. Add an Android app with package `dev.synk.synk`; download `google-services.json`
   and give it to whoever builds the APK (it goes to `app/android/app/`, see
   `app/README.md`; never commit it).
3. Project settings -> Service accounts -> Generate new private key. Copy the JSON to
   the VM, outside the repository:

       vm$ mkdir -p /opt/synk/deploy/secrets/fcm
       vm$ mv ~/service-account.json /opt/synk/deploy/secrets/fcm/service-account.json
       vm$ sudo chown 10001 /opt/synk/deploy/secrets/fcm/service-account.json
       vm$ chmod 600 /opt/synk/deploy/secrets/fcm/service-account.json

4. In `.env`: `SYNK_FCM_PROJECT_ID=<project id>` and
   `SYNK_FCM_CREDENTIALS_PATH=/run/synk/fcm/service-account.json`, then
   `docker compose up -d synk-server`. The log says `push: FCM enabled`
   (`push: not configured` means the variables are unset).
5. The Firebase Cloud Messaging API (V1) must be enabled for the project (Project
   settings -> Cloud Messaging; it is on by default for new projects).

To turn push off again, unset both variables and restart. Rotate the key by generating
a new one, replacing the file, restarting, then deleting the old key in the console.

### 5b. Account approval and the admin dashboard

New accounts wait for your approval before they can add people or send files
(`SYNK_REQUIRE_APPROVAL=true`, the default; set `false` to let anyone in). Accounts that
existed before this feature are already approved. You approve them on a small web page:

1. Pick a long passphrase and put it in `.env`: `SYNK_ADMIN_PASSWORD=<passphrase>`
   (a secret, like the database password). Without it the dashboard does not exist
   (`/admin` answers 404).
2. `docker compose up -d synk-server` (the server hashes the passphrase with Argon2id at
   start-up and keeps only the hash).
3. Open `https://api.<SYNK_DOMAIN>/admin` in a browser, log in as `admin` with the
   passphrase. Sessions last 8 hours; Log out ends one sooner. Five wrong attempts per
   minute per IP are allowed, then it waits.
4. "Waiting for approval" lists new accounts (username, when they registered, a short
   device-key fingerprint). Approve the usernames you expect; Reject the rest. The app
   switches from "Waiting for approval" to the normal screens by itself.
5. "Accounts" lists approved and disabled accounts. Disable logs the device out at once,
   cuts its relay connection, and hides it from everyone; Enable undoes it.

To change the passphrase, edit `.env` and restart `synk-server`. Failed logins appear in
the logs as `admin login failed` (never with the password).

### 5c. TCP congestion control

Relayed transfers and held-file uploads/downloads cross TCP between the client and
Caddy (and between synk-server and object storage). Linux's default, CUBIC, slows down
sharply under random loss, which is common on mobile networks; the `tests/net` baseline
measured relayed `lossy-wifi` below 0.55 Mbit/s. The compose file therefore sets
`net.ipv4.tcp_congestion_control` to `SYNK_TCP_CONGESTION` (default `bbr`) for Caddy
and synk-server only. It changes how fast this side sends (server -> client); the
client's own stack still decides the upload direction.

BBR needs the host's `tcp_bbr` module. Docker loads it when the container starts, and
`server-bootstrap.sh provision` also loads it at every boot. Check after a deploy:

    vm$ docker compose exec caddy cat /proc/sys/net/ipv4/tcp_congestion_control   # bbr

If a container fails to start with `invalid argument` on that sysctl, the kernel has
no BBR: set `SYNK_TCP_CONGESTION=cubic` in `.env` and run `docker compose up -d`.
The speed effect has not been measured yet; measure it with the network-testing
profiles (relayed `4g` and `lossy-wifi`) before quoting numbers.

## 6. Hold storage

Choose one. Held files are always encrypted end to end; the server cannot read them.

### 6a. Vultr Object Storage (recommended when offered in your region)

1. Vultr console -> Products -> Object Storage -> Add, **same location as the VM** if
   possible. Note the **hostname** (e.g. `xxx1.vultrobjects.com`), **access key**, and
   **secret key**.
2. Create a **dedicated** bucket and its lifecycle rule. Vultr's console can create
   buckets; the lifecycle rule needs the S3 API. From your Mac (or the VM) with the AWS
   CLI in a container, so nothing is installed:

       $ export AWS_ACCESS_KEY_ID=...  AWS_SECRET_ACCESS_KEY=...   # this shell only
       $ EP=https://xxx1.vultrobjects.com
       $ s3() { docker run --rm -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY \
             -e AWS_DEFAULT_REGION=us-east-1 -v "$PWD:/w" -w /w \
             amazon/aws-cli:2.27.0 --endpoint-url "$EP" "$@"; }
       $ s3 s3api create-bucket --bucket synk-holds-RANDOMSUFFIX
       $ cat > lifecycle.json <<'EOF'
       {"Rules": [
         {"ID": "synk-holds-7d", "Status": "Enabled", "Filter": {"Prefix": ""},
          "Expiration": {"Days": 7},
          "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 1}}
       ]}
       EOF
       $ s3 s3api put-bucket-lifecycle-configuration --bucket synk-holds-RANDOMSUFFIX \
             --lifecycle-configuration file://lifecycle.json
       $ s3 s3api get-bucket-lifecycle-configuration --bucket synk-holds-RANDOMSUFFIX
       $ rm lifecycle.json; unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY

   The 7-day rule is the third safety net: the server deletes on delivery, its sweeper
   deletes expired holds every 5 minutes, and every read checks expiry. If the provider
   rejects `AbortIncompleteMultipartUpload`, drop that line (the server stores segments
   with single PUTs).
3. Credentials need list, get, put, and delete (incl. multi-object delete) on that
   bucket only. If Vultr offers scoped keys or bucket policies, restrict them to the
   bucket; otherwise use a separate Object Storage subscription for Synk so the key
   cannot reach other data.
4. In `.env`:

       SYNK_HOLD_STORAGE=s3
       SYNK_S3_ENDPOINT=https://xxx1.vultrobjects.com
       SYNK_S3_REGION=us-east-1
       SYNK_S3_BUCKET=synk-holds-RANDOMSUFFIX
       SYNK_S3_ACCESS_KEY_ID=...
       SYNK_S3_SECRET_ACCESS_KEY=...
       SYNK_S3_PATH_STYLE=true

### 6b. No object storage in the region: `fs` on Vultr Block Storage

Simplest alternative. Attach a Block Storage volume in the VM's region sized for your
worst case (§1), mount it, give it to uid 10001, and point the server at it:

    vm$ lsblk                                   # find the new disk, e.g. /dev/vdb
    vm$ sudo mkfs.ext4 -L synk-holds /dev/vdb   # ONLY on a new, empty volume
    vm$ sudo mkdir -p /mnt/synk-holds
    vm$ echo 'LABEL=synk-holds /mnt/synk-holds ext4 defaults,nofail 0 2' | sudo tee -a /etc/fstab
    vm$ sudo mount -a && sudo chown 10001:10001 /mnt/synk-holds && sudo chmod 700 /mnt/synk-holds

`.env`: `SYNK_HOLD_STORAGE=fs` and `SYNK_HOLDS_DIR=/mnt/synk-holds`. The server's sweeper
and delete-on-delivery keep it clean; add a weekly safety net for anything older than
7 days:

    vm$ ( sudo crontab -l 2>/dev/null; echo '30 4 * * 0 find /mnt/synk-holds -type f -mtime +7 -delete' ) | sudo crontab -

(If Block Storage is not offered either, `SYNK_HOLDS_DIR` can stay empty: a Docker
volume on the root disk. Then size the VM's disk for it.)

### 6c. No object storage, but you want S3: profile `s3local`

Runs SeaweedFS (an S3-compatible server) in the stack, reachable only on the compose
network, with one identity limited to the bucket and a 7-day TTL on the bucket. MinIO no
longer publishes container images, so it is not used. Put its data on Block Storage
(`SYNK_S3LOCAL_DIR=/mnt/synk-s3local`, prepared as in 6b). `.env`:

    SYNK_HOLD_STORAGE=s3
    SYNK_S3_ENDPOINT=http://s3local:8333
    SYNK_S3_ALLOW_HTTP=true
    SYNK_S3_BUCKET=synk-holds
    SYNK_S3_ACCESS_KEY_ID=<openssl rand -hex 16>
    SYNK_S3_SECRET_ACCESS_KEY=<openssl rand -hex 32>

and add `--profile s3local` to every `docker compose` command (or put
`COMPOSE_PROFILES=s3local` in `.env`). This is what the local smoke test uses.

## 7. First deploy

    vm$ cd /opt/synk/deploy
    vm$ docker compose build            # 10-25 min on 2 vCPU the first time
    vm$ docker compose up -d
    vm$ docker compose ps               # all "healthy" within a few minutes
    vm$ docker compose logs -f caddy cert-sync synk-server   # Ctrl-C to stop following

What you should see: Caddy obtains certificates for the three hosts ("certificate
obtained successfully"); `cert-sync` prints "installed certificate for
relay.example.com from acme-v02.api.letsencrypt.org-directory"; `synk-server` logs
"relay listening" with `quic: Some(0.0.0.0:7842)` and then `/healthz` requests.

If `synk-server` stays "waiting" for `cert-sync`: DNS for `relay.example.com` is wrong
or ports 80/443 are blocked; read `docker compose logs caddy`.

## 8. Migrations

`synk-server` applies the embedded migrations (`server/migrations`) at every start
(`SYNK_RUN_MIGRATIONS=true`; safe with several instances thanks to an advisory lock).
Check what is applied:

    vm$ docker compose exec postgres psql -U synk -d synk -c \
          'SELECT version, description, success, installed_on FROM _sqlx_migrations ORDER BY version'

Migrations are forward-only. Take a backup (§10) before every upgrade that brings new
migrations; rolling back the code does not roll back the schema.

## 9. Smoke test (from your Mac)

The same script `just deploy-up-local` runs locally. It registers two throwaway
devices (`smoke_<time>_a`/`_b`; the names stay taken until the 90-day release),
connects them, checks the invite link, `/v1/events`, presence through the relay over
HTTPS, and a hold round trip, and checks the relay host, `generate_204` over plain
HTTP, the invite page, and `assetlinks.json`:

    $ SYNK_DOMAIN=example.com SYNK_CLI="cargo run -q --release -p synk-cli --" \
        deploy/scripts/smoke.sh

It ends with `SMOKE OK`. Also check, by hand:

- QUIC address discovery: in the script's output, the `published {...}` line of the
  online device should list your public IP among its addresses. From any machine,
  `docker compose logs synk-server | grep 'relay listening'` on the VM shows the UDP
  listener; the Vultr firewall must allow UDP 7842.
- TLS: `curl -sI https://api.example.com/healthz` shows HTTP/2 200; the certificate
  is from Let's Encrypt (`curl -vI ... 2>&1 | grep issuer`).
- No token in logs: open `https://example.com/i/testtoken123456789` in a browser, then
  `docker compose logs caddy | grep testtoken` prints nothing.

## 10. Backups

**What needs backing up:** only PostgreSQL (registered usernames and device keys,
contacts, invites). **Held files need no backup**: they are encrypted, live at most
24 h, and a lost hold is simply sent again. Caddy's certificates are re-issued
automatically. `.env` holds secrets: keep a copy in your password manager.

Daily dump at 03:15 UTC, 14 days kept on the VM:

    vm$ sudo touch /var/log/synk-backup.log && sudo chown deploy /var/log/synk-backup.log
    vm$ ( crontab -l 2>/dev/null; echo '15 3 * * * /opt/synk/deploy/scripts/backup-db.sh >>/var/log/synk-backup.log 2>&1' ) | crontab -
    vm$ /opt/synk/deploy/scripts/backup-db.sh          # run once now
    vm$ ls -l /opt/synk/deploy/backups/

**Off the VM** (a backup on the same disk does not survive losing the VM): copy the
dumps daily to a *separate* bucket (not the holds bucket, whose 7-day rule would
delete them; give it a 30-day expiry rule), e.g. at 03:45:

    docker run --rm -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -v /opt/synk/deploy/backups:/b:ro \
      amazon/aws-cli:2.27.0 --endpoint-url https://xxx1.vultrobjects.com \
      s3 sync /b s3://synk-db-backups-RANDOMSUFFIX/

(Put those two keys in a root-only file and source it from the cron line; never in the
crontab itself.) Or simply `rsync` them to your Mac weekly.

**Restore test (monthly, and after any backup change):** restores the newest dump
into a throwaway PostgreSQL container and prints row counts; it does not touch the
running stack:

    vm$ /opt/synk/deploy/scripts/restore-test.sh

**Real restore** (VM lost or database corrupted): deploy as in §3-§7 but before the
first `up`, start only PostgreSQL and load the dump:

    vm$ docker compose up -d postgres
    vm$ docker compose cp synk-XXXX.dump postgres:/tmp/r.dump
    vm$ docker compose exec postgres pg_restore -U synk -d synk --clean --if-exists --no-owner /tmp/r.dump
    vm$ docker compose up -d

Users keep their usernames and contacts; holds that were in flight are lost and are
re-sent.

## 11. Upgrades

    vm$ /opt/synk/deploy/scripts/backup-db.sh
    vm$ docker tag synk-server:local synk-server:previous    # keep the running image
    $ rsync ... (as in §4)            # or: vm$ cd /opt/synk && git pull
    vm$ cd /opt/synk/deploy && docker compose build synk-server
    vm$ docker compose up -d
    vm$ docker compose exec -T caddy caddy reload --config /etc/caddy/Caddyfile   # if the Caddyfile changed
    vm$ docker compose ps                    # all healthy
    $ SYNK_DOMAIN=example.com SYNK_CLI="cargo run -q --release -p synk-cli --" deploy/scripts/smoke.sh

Restarting `synk-server` drops relay and event connections for a few seconds; clients
reconnect by themselves, and transfers resume from their last verified chunk. Do it
in a quiet hour. Base images (`postgres:17-alpine`, `caddy:2.11-alpine`,
`alpine:3.22`) are refreshed with `docker compose pull && docker compose up -d`
monthly. Stay on PostgreSQL 17 unless you plan a major-version upgrade (dump, new
volume, restore). After an upgrade, free disk with `docker image prune` and
`docker builder prune --keep-storage 5GB`.

## 12. Rollback

If the new version misbehaves:

    vm$ cd /opt/synk/deploy
    vm$ docker tag synk-server:previous synk-server:local && docker compose up -d synk-server

This works as long as the new version added no migration. If it did, the old binary
may refuse or misread the new schema: restore the backup you took before the upgrade
(§10 "Real restore", which loses changes made since) or fix forward. Note the commit of
every deploy so you can rebuild any version.

## 13. Logs

All containers log to Docker's `local` driver, rotated at 20 MB x 5 files each
(compressed), under `/var/lib/docker/containers/`.

    vm$ docker compose logs --since 1h synk-server       # JSON lines (SYNK_LOG_FORMAT=json)
    vm$ docker compose logs -f caddy                     # access logs for api. and relay.
    vm$ docker compose logs cert-sync

`synk-server` never logs keys, tokens, nonces, signatures, or file bytes; usernames only
at `SYNK_LOG=debug` (do not leave debug on). Caddy redacts `Authorization` headers and
writes no access log for the apex host (invite tokens). Backups log to
`/var/log/synk-backup.log`.

## 14. Monitoring and health

- **Health endpoint**: `https://api.example.com/healthz` returns 200 when the server and
  database answer. Add it to a free external uptime monitor (e.g. UptimeRobot,
  Better Stack) with 1-5 minute checks, plus `https://relay.example.com/` (200) as a
  second check. Docker also health-checks every container; `docker compose ps` shows
  it, and `restart: unless-stopped` restarts crashed containers.
- **Disk** (most likely real problem: holds, logs, images). A cron alert at 80 %:

      vm$ cat > ~/disk-alert.sh <<'EOF'
      #!/bin/sh
      for m in / /mnt/synk-holds; do
        [ -d "$m" ] || continue
        use=$(df --output=pcent "$m" | tail -1 | tr -dc 0-9)
        [ "$use" -ge 80 ] && echo "synk-1: $m at ${use}% full"
      done
      EOF
      vm$ chmod +x ~/disk-alert.sh
      vm$ ( crontab -l; echo 'MAILTO=you@example.com'; echo '*/30 * * * * ~/disk-alert.sh' ) | crontab -

  Cron mail needs a mail relay (`sudo apt install msmtp-mta` and an SMTP account), or
  replace `echo` with a `curl` to a push service such as ntfy.sh. With object storage,
  watch the bucket size in the Vultr console too.
- **Vultr console graphs**: CPU, bandwidth (compare with the plan's included
  transfer), disk I/O. Set a Vultr billing alert.
- **Certificates**: Caddy renews automatically; `docker compose logs caddy | grep -i error`
  weekly, and an uptime monitor with certificate-expiry alerts catches a failure.

## 15. Day-to-day commands

    vm$ cd /opt/synk/deploy
    vm$ docker compose ps                      # status and health
    vm$ docker compose restart synk-server     # restart one service
    vm$ docker compose down                    # stop everything (data volumes are kept)
    vm$ docker compose up -d                   # start again
    vm$ docker system df                       # Docker disk use

Never run `docker compose down -v` in production: `-v` deletes the database volume.

## 16. Cost drivers

All prices are for you to verify on vultr.com; they change.

| Driver | What drives it | Notes |
|---|---|---|
| VM plan | vCPU/RAM, monthly | 2 vCPU / 4 GB is the starting point (§1) |
| Bandwidth (egress) | relayed bytes + held downloads (+ S3 traffic if billed) | Plans include a monthly transfer allowance; overage is billed per GB. Inbound is typically free. This is the cost that grows with use |
| Object Storage | flat monthly fee for a storage + transfer allowance, then per GB | Transfer between the VM and a bucket in another region may count as egress |
| Block Storage | per GB-month provisioned | Only for the `fs`/`s3local` options |
| Backups | VM snapshots/backups if enabled | Optional; database dumps are tiny |
| Domain | yearly | |

Ways to lower cost: more direct connections (no relay), lower
`SYNK_HOLD_MAX_SENDER_BYTES`, and the relay rate cap `SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC`
(set from network-testing numbers, task 19).

## 17. Things the owner must verify (not checked by anyone yet)

1. **Region**: Vultr has a Johannesburg location for your plan, and it is actually the
   lowest-latency choice from your users (§1).
2. **Object Storage in that region**: offered or not; its hostname; whether VM <->
   bucket traffic in the same location is free; whether it accepts the lifecycle
   rule in §6a and multi-object delete; whether keys can be scoped to one bucket.
3. **Egress pricing**: included transfer per plan, overage price per GB, whether
   Object Storage transfer counts against it.
4. **Block Storage availability** in the region if you choose §6b/§6c.
5. **Android App Links**: the application id that actually ships. `app/android`
   currently builds `dev.synk.synk`, which is also the deployment default. Set
   `SYNK_ANDROID_PACKAGE` to the shipped id and `SYNK_ANDROID_CERT_SHA256` to the
   signing certificate fingerprint(s) (Play Console -> App integrity, or
   `keytool -list -v -keystore ...`), then check with
   `https://digitalassetlinks.googleapis.com/v1/statements:list?source.web.site=https://example.com&relation=delegate_permission/common.handle_all_urls`.
   The app's manifest also needs an `autoVerify` intent filter for `https://example.com/i/`
   (app task, not deployment).
6. **Invite page wording and download link**: `deploy/www/invite.html` has placeholder
   text; set `SYNK_APP_DOWNLOAD_URL=https://example.com/` once the download page is
   live (§19).
7. **Relay rate cap and VM size** from real measurements (network-testing profiles,
   task 19) rather than the estimates in §1.
8. **Your IP for SSH**: if your home IP changes, update the Vultr firewall and `ufw`
   (Vultr's web console still works without SSH).

## 18. Local rehearsal (on your Mac)

`just deploy-up-local` runs this same stack on your Mac (domain `synk.internal`,
Caddy's local CA instead of Let's Encrypt, SeaweedFS as the S3 store, host ports
18080/18443/17842) and the smoke test inside a container. `just deploy-down-local`
removes it with its volumes. Differences from production: no ACME, and the smoke
test's online device uses a plain-HTTP relay listener that exists only in the local
overlay (synk-cli's relay client trusts only public certificate authorities).

## 19. Download site

The GitHub repository is private, so testers cannot download the Release assets.
Instead `https://example.com/` serves a download page with the app files, from
`/srv/synk-site` on the VM (outside the repository checkout):

    /srv/synk-site/index.html  site.css  site.js  fonts/
    /srv/synk-site/favicon.svg  favicon-32.png  apple-touch-icon.png  logo.svg
    /srv/synk-site/downloads/manifest.json            versions, sizes, SHA-256, dates
    /srv/synk-site/downloads/<version>/Synk-<version>-macos-arm64.zip
    /srv/synk-site/downloads/<version>/Synk-<version>-android.apk

GitHub Actions fills it on every release (the `site` job in `release.yml`) and when
the page's sources in `site/` change (`site.yml`); it keeps the newest 5 versions.
Caddy mounts the directory read-only (`SYNK_SITE_DIR`, default `/srv/synk-site`) and
serves `/` (5-minute cache), `/site.css`, `/site.js`, `/fonts/*` (long cache), the
icons `/favicon.svg`, `/favicon-32.png`, `/apple-touch-icon.png`, `/logo.svg` (one-day
cache; the copies in `deploy/www/` answer while `/srv/synk-site` is empty), and
`/downloads/*` (`.apk` as `application/vnd.android.package-archive`, `.zip` as
`application/zip`, always `Content-Disposition: attachment`, long cache). Like the
invite page, the apex host writes no access log. Until the first upload, `/` answers
404. Workflow setup (GitHub environment, secrets, variables): `docs/RELEASING.md`
"Download site".

Uploads use their own account, `synk-site`, which can do nothing but rsync inside
`/srv/synk-site`:

- its only SSH key is forced to `rrsync -munge /srv/synk-site` (both in
  `authorized_keys`, with `restrict`, and by an sshd `Match User synk-site` block with
  `ForceCommand`): no shell, no other command, no port/agent/X11 forwarding, no tty,
  paths outside the directory (`..`, absolute paths) refused, symlinks munged;
- `authorized_keys` belongs to root, so the account cannot change it;
- it has no password and is not in `sudo` or `docker`.

`rrsync` comes with Ubuntu 24.04's `rsync` package (`/usr/bin/rrsync`, rsync 3.2.7;
options `-ro`, `-wo`, `-munge`, `-no-del`, `-no-lock`) and needs `python3`. The account
is deliberately not `-wo` (write-only): each deploy reads back
`downloads/manifest.json` and the directory listing (all public on the website anyway)
and deletes versions beyond the newest 5.

1. On your Mac, make a key pair used only by GitHub Actions:

       $ ssh-keygen -t ed25519 -N '' -C synk-site-deploy -f ~/.ssh/synk-site-deploy

2. Get the repository onto the VM (§4 or §11), then create the account (idempotent;
   re-run it to replace the key):

       $ scp ~/.ssh/synk-site-deploy.pub deploy@VM_IP:/tmp/
       vm$ sudo /opt/synk/deploy/scripts/site-user-setup.sh /tmp/synk-site-deploy.pub
       vm$ rm /tmp/synk-site-deploy.pub

   It prints the VM's ed25519 host key; compare its fingerprint with
   `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` on the VM.

3. **Let GitHub's runners reach SSH.** §3 allows TCP 22 only from your own IP, but
   GitHub-hosted runners connect from changing addresses (thousands of ranges listed
   under `actions` in `https://api.github.com/meta`, too many for the Vultr firewall).
   The simple choice is to open TCP 22 to everyone: password logins are already off
   (§3), every account needs a key, and `fail2ban` bans repeated failures.

       Vultr Firewall: TCP 22, source anywhere (IPv4)
       vm$ sudo ufw allow 22/tcp

   If you do not want SSH open to the internet, the alternatives are a self-hosted
   runner or a VPN such as Tailscale on the runner; both are outside this runbook. A
   different SSH port is possible: set the `SITE_PORT` variable (docs/RELEASING.md).

4. Mount the directory into Caddy (once, after updating the repository on the VM; the
   mount is in `docker-compose.yml`):

       vm$ cd /opt/synk/deploy && docker compose up -d caddy

   If Docker started before step 2, it created `/srv/synk-site` as root; the script
   already handed it to `synk-site`.

5. Check from your Mac that the account is locked down (each must fail as shown):

       $ ssh -i ~/.ssh/synk-site-deploy synk-site@VM_IP              # PTY allocation request failed
       $ ssh -i ~/.ssh/synk-site-deploy synk-site@VM_IP id           # rrsync error: ... does not run rsync
       $ rsync -e "ssh -i ~/.ssh/synk-site-deploy" /etc/hosts synk-site@VM_IP:../x   # do not use .. in arg

   (macOS's own `rsync` is openrsync; use Homebrew's `rsync` for the last one if it
   complains.)

6. Add the key and host key to GitHub (docs/RELEASING.md "Download site"), then run
   Actions -> Site -> Run workflow once. Afterwards set
   `SYNK_APP_DOWNLOAD_URL=https://example.com/` in `.env` and
   `docker compose up -d caddy`, so the invite page's "Get Synk" link points here.

Disk: two files per version, five versions (about 0.7 GB at today's sizes). Bandwidth:
every download is VM egress (§16). To remove a version by hand, delete its directory
and run the Site workflow; the next deploy drops it from the manifest. To revoke the
key, empty `/var/lib/synk-site/.ssh/authorized_keys` (or `sudo userdel synk-site`;
the files stay).

## 20. Deploying with GitHub Actions

`.github/workflows/deploy.yml` (environment `production`) sets up and updates the VM
from GitHub variables and secrets only. Every one of them, with sample values, the
DNS records, and the exact `gh` commands is in **`domain.env`** at the repository root.
Until the `SERVER_HOST` variable exists, every run prints a notice and succeeds.

**When it runs:** every push to `main` that changes `deploy/` or `server/` (not
`*.md`); after every release (`release.yml` job `server`, building the release tag);
and by hand: Actions -> Deploy -> Run workflow (branch `main`), with inputs
`bootstrap` and `ref` (a release tag `vX.Y.Z` to roll back to).

**What a run does:**

1. **Settings and server access** (`deploy/scripts/ci-deploy.sh config`, then
   `access`). Checks every variable and secret first (a missing `SYNK_DB_PASSWORD` or
   `SYNK_ADMIN_PASSWORD` stops the run with the command that creates it; the database
   password is never generated, it must stay the same forever). Then logs in as
   `deploy` with `DEPLOY_SSH_KEY`, host key pinned by `SERVER_KNOWN_HOSTS`. If that
   works, nothing else happens here. If it fails and `SERVER_ROOT_PASSWORD` (or
   `SERVER_ROOT_SSH_KEY`) exists, it **bootstraps** the VM as root with
   `deploy/scripts/server-bootstrap.sh`:
   - `provision`: Docker Engine + compose plugin from Docker's apt repository (key
     fingerprint checked), `ufw` (deny incoming except 22/tcp, 80/tcp, 443/tcp,
     7842/udp), `fail2ban` (sshd jail: 5 failures in 10 min -> 1 h ban),
     `unattended-upgrades`, a 2 GB swap file, the user `deploy` (group `docker`, no
     password, **no sudo**, the public half of `DEPLOY_SSH_KEY` with `restrict`, plus
     your own keys from `SERVER_ADMIN_SSH_KEYS`), `/opt/synk/deploy`, the hold directory
     (`SYNK_HOLDS_DIR`, default `/srv/synk-holds`, uid 10001, mode 700), the
     `synk-site` upload account (§19, from `SITE_SSH_PUBLIC_KEY`), and the daily backup
     cron job of §10 (as `deploy`, log in `/var/log/synk-backup.log`);
   - checks that `deploy` can now log in (if not, it stops here: SSH is untouched);
   - `harden`: `/etc/ssh/sshd_config.d/10-synk-hardening.conf` with
     `PermitRootLogin no`, `PasswordAuthentication no`, `KbdInteractiveAuthentication no`,
     verified with `sshd -t` and `sshd -T` before sshd reloads;
   - checks that `deploy` still logs in and that root is now refused.

   Every step is idempotent. Once `deploy` works, the root step is skipped entirely
   (also when `bootstrap` is ticked), so **delete `SERVER_ROOT_PASSWORD` after the
   first green run**; root keeps its password only for the Vultr web console.
2. **Build** (no secrets in this job): `deploy/Dockerfile` for `linux/$SERVER_ARCH`
   (default `amd64`, on a native runner), tagged `synk-server:<version>` for releases
   and `synk-server:sha-<12 hex>` otherwise, pushed to
   `ghcr.io/rapando/synk-server:<tag>` with the job's `GITHUB_TOKEN` (`packages: write`
   on this job only) and the label `org.opencontainers.image.source`, which links the
   package to the repository. The job outputs the image digest, and the deploy uses
   `ghcr.io/rapando/synk-server@sha256:...` so the VM runs exactly what was built.
   The package is public because the repository is public; to make it private later,
   use the package's Settings page (Danger Zone -> Change visibility) or
   `gh api -X PATCH /user/packages/container/synk-server/visibility -f visibility=private`
   (check the current endpoint in GitHub's docs). The deploy still works then: the pull
   uses the job token (`packages: read`), which the linked repository grants.
3. **Deploy** (`ci-deploy.sh deploy`):
   - rsync of `deploy/` (from the built commit or tag) to `/opt/synk/deploy`, deleting
     stale files but never `.env`, `backups/`, or `secrets/`;
   - `/opt/synk/deploy/.env` written from the variables and secrets (mode 600, owner
     `deploy`; values single-quoted). **Do not edit it on the VM**: the next run
     replaces it. Change the GitHub variable or secret and run Deploy instead.
     Settings without their own variable go in `SYNK_SERVER_ENV_EXTRA`;
   - the image pull (`deploy/scripts/pull-image.sh`, run on the VM): kills any leftover
     `docker load` of `deploy` from an older run, logs in to ghcr.io with the job token
     (sent over SSH stdin, never written to disk or printed), `timeout 600 docker pull`
     by digest, logs out again (also on failure), and tags it `synk-server:<tag>` so
     compose and the steps below are unchanged. Large images are no longer streamed over
     SSH (that hung for an hour once). Every blocking remote command has a `timeout`,
     SSH sends keep-alives every 15 s, and the deploy job stops after 30 minutes; the hold directory and
     `secrets/fcm` handed to uid 10001 through a throwaway container (deploy has no
     sudo); the FCM key, if `SYNK_FCM_SERVICE_ACCOUNT_JSON` is set, written there as
     uid 10001, mode 600;
   - `docker compose pull postgres caddy cert-sync`, then
     `docker compose up -d --no-build --remove-orphans --wait` (up to 15 min: the first
     start waits for the relay certificate, so **DNS must point at the VM first**).
     Migrations run when `synk-server` starts (§8). Then
     `docker compose exec -T caddy caddy reload --config /etc/caddy/Caddyfile`, because
     `up` does not restart Caddy for a changed Caddyfile; a failed reload fails the
     deploy. On failure it prints the last log lines of each service;
   - keeps the three newest `synk-server` images (for rollback) and prunes the rest;
   - waits for `https://api.<domain>/healthz` (5 min), then runs
     `deploy/scripts/smoke.sh` with `SMOKE_ACCOUNTS=0`: health, relay over TLS and plain
     HTTP, WebSocket upgrade, invite page, `assetlinks.json`. It registers **no**
     accounts in production (with `SYNK_REQUIRE_APPROVAL=true` they would stay
     pending). The full smoke test (§9) stays manual. With approval on, its two
     throwaway `smoke_…` accounts cannot log in until approved at
     `https://api.<domain>/admin`, so run it while `SYNK_REQUIRE_APPROVAL=false` (set the
     variable, run Deploy, test, set it back, run Deploy) or skip it.

**First deployment, in order** (commands in `domain.env` section 4):

1. Create the VM (Vultr: Cloud Compute, Ubuntu 24.04 x64, §1 for region and size). Do
   **not** link a Vultr Firewall group, or link one that allows TCP 22 from anywhere
   plus 80/443/tcp and 7842/udp: GitHub's runners connect from changing addresses
   (§19 step 3). Note the IP and root password.
2. Buy the domain and add the three A records (§2); wait until `dig` shows them.
3. Create the `production` environment (deployable only from `main`), the keys, the
   variables, and the secrets. Get the host key with `ssh-keyscan` and compare its
   fingerprint with the one the Vultr web console shows for
   `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`.
4. Run Deploy with `bootstrap` ticked. Watch it; the first run takes 20-40 minutes
   (packages, the Rust build, the first certificates).
5. Delete `SERVER_ROOT_PASSWORD` (and `SERVER_ROOT_SSH_KEY`).
6. Run the Site workflow once (§19); the `site` environment uses the same host key
   value as `SERVER_KNOWN_HOSTS`.

**On the VM afterwards** (with your key in `SERVER_ADMIN_SSH_KEYS`):
`ssh deploy@<ip>`, then `cd /opt/synk/deploy` and the commands of §10-§15 work as
written (`docker compose ps`, `logs`, `backup-db.sh`, `restore-test.sh`). `deploy` has
no sudo; membership in `docker` is root-equivalent, so its keys are as valuable as root's.

**Rollback:** Actions -> Deploy -> Run workflow, `ref` = the previous release tag
(e.g. `v0.2.0`): it rebuilds that tag and deploys it with that tag's `deploy/` files.
§12's caveat applies: migrations are not rolled back.

**Changing settings:** change the variable or secret, then Run workflow (no `ref`).
Never change `SYNK_DB_PASSWORD` this way alone: PostgreSQL keeps the password of its
first start. To rotate it, first
`docker compose exec postgres psql -U synk -d synk -c "ALTER ROLE synk PASSWORD '<new>'"`
on the VM, then update the secret and run Deploy.

**Root-only changes after the bootstrap** (root SSH is off, deploy has no sudo): open
the Vultr web console as root. The scripts are on the VM after every deploy:

    # new site key:
    bash /opt/synk/deploy/scripts/site-user-setup.sh 'ssh-ed25519 AAAA... synk-site-deploy'
    # new deploy key / admin keys (replaces the managed block in authorized_keys):
    bash /opt/synk/deploy/scripts/server-bootstrap.sh provision --deploy-key /root/deploy.pub --admin-keys /root/admin.pub

**Not done by the workflow:** the Vultr firewall group, Block Storage mounts (§6b),
the S3 bucket and its lifecycle rule (§6a), off-VM backup copies (§10), uptime
monitoring (§14). The manual path's SSH rule (§3: port 22 only from your IP) does not
fit GitHub-hosted runners; here SSH is open to the internet, protected by key-only
logins, no root login, and fail2ban. Docker-published ports bypass `ufw`; the compose
file publishes only 80, 443, and 7842/udp.
