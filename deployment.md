# First production deployment

This guide takes you from nothing to a running Synk server and download page.
Replace `synk.net` with your domain and `203.0.113.10` with your server's IP
everywhere below. Every setting is also described in `domain.env`; the details are in
`deploy/RUNBOOK.md` §20 and `docs/RELEASING.md` "Download site".

Run all commands on your Mac, inside the repository folder.

## 1. Before you start

- A domain you can buy (or already own) and edit DNS for.
- A Vultr account.
- `gh` installed and logged in (`gh auth status`) as a repository admin.
- About 30 minutes of your time; the first deploy then runs 20-40 minutes by itself.

Set the repository once for this shell:

```sh
REPO=rapando/synk
```

## 2. Buy the domain and create the server

1. Buy the domain at any registrar.
2. In Vultr: Deploy -> Cloud Compute -> Ubuntu 24.04 x64, 2 vCPU / 4 GB, region
   Johannesburg (or the nearest to your users). Deploy it.
3. Open the instance -> Overview. Write down the IP address and the root password.
4. Firewall group: optional. The first deploy turns on the server's own firewall
   (22/tcp, 80/tcp, 443/tcp, 7842/udp). If you link a Vultr firewall group, it must
   allow the same four, with 22/tcp open to anywhere (GitHub connects from changing
   addresses).

Check: the instance shows "Running" in Vultr.

## 3. DNS

At your DNS host, add three A records, all pointing to the server IP (TTL 300):

| Type | Name | Value |
|---|---|---|
| A | `synk.net` (apex, `@`) | `203.0.113.10` |
| A | `api.synk.net` | `203.0.113.10` |
| A | `relay.synk.net` | `203.0.113.10` |

Do not add AAAA records.

```sh
dig +short synk.net api.synk.net relay.synk.net
```

Check: it prints the IP three times. Wait until it does before step 7.

## 4. Keys and passwords

1. Two SSH keys, without passphrases (one for CI, one for the download page upload):

   ```sh
   ssh-keygen -t ed25519 -N '' -C synk-deploy -f ~/.ssh/synk_deploy
   ssh-keygen -t ed25519 -N '' -C synk-site -f ~/.ssh/synk_site
   ```

   Check: `ls ~/.ssh/synk_deploy* ~/.ssh/synk_site*` lists four files.

2. The server's host key, naming both the IP and the domain on one line:

   ```sh
   ssh-keyscan -t ed25519 203.0.113.10 \
     | sed 's/^203\.0\.113\.10 /203.0.113.10,synk.net /' > ~/.ssh/synk_known_hosts
   ssh-keygen -lf ~/.ssh/synk_known_hosts
   ```

   Now compare with the server itself: in Vultr open the instance, click
   "View Console" (the monitor icon, top right), log in as `root` with the password,
   and run:

   ```sh
   ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
   ```

   Check: both `SHA256:...` fingerprints are identical. If not, stop (see Troubleshooting).

3. The database password. Generate it and save it in your password manager. It must
   never change later.

   ```sh
   openssl rand -hex 32
   ```

4. The admin password (at least 12 characters, no single quotes). Choose one or run
   `openssl rand -base64 24`, and save it in your password manager.

## 5. GitHub environments

Create `production` and `site`, each deployable only from `main`:

```sh
for ENV in production site; do
  echo '{"deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}' \
    | gh api -X PUT "repos/$REPO/environments/$ENV" --input -
  gh api -X POST "repos/$REPO/environments/$ENV/deployment-branch-policies" -f name=main -f type=branch
done
```

Check: `gh api repos/$REPO/environments --jq '.environments[].name'` lists both.

## 6. Variables and secrets

Variables (not secret):

```sh
gh variable set SERVER_HOST         --env production --repo "$REPO" --body 203.0.113.10
gh variable set SYNK_DOMAIN         --env production --repo "$REPO" --body synk.net
gh variable set SYNK_ACME_EMAIL     --env production --repo "$REPO" --body you@example.com
gh variable set SERVER_ROOT_USER    --env production --repo "$REPO" --body root
gh variable set SITE_SSH_PUBLIC_KEY --env production --repo "$REPO" < ~/.ssh/synk_site.pub
# Recommended: your own key, so you can log in to the server later
gh variable set SERVER_ADMIN_SSH_KEYS --env production --repo "$REPO" < ~/.ssh/id_ed25519.pub

gh variable set SITE_HOST --env site --repo "$REPO" --body synk.net
gh variable set SITE_USER --env site --repo "$REPO" --body synk-site

# The same domain again, at REPOSITORY level (no --env): the app builds read it to
# give the apps the server address (step 11). The production one above is for deploys.
gh variable set SYNK_DOMAIN --body synk.net --repo "$REPO"
```

Secrets. When a command has no `<` file, `gh` asks you to paste the value, so it
never lands in your shell history:

```sh
gh secret set SERVER_ROOT_PASSWORD --env production --repo "$REPO"   # paste the Vultr root password
gh secret set SERVER_KNOWN_HOSTS   --env production --repo "$REPO" < ~/.ssh/synk_known_hosts
gh secret set DEPLOY_SSH_KEY       --env production --repo "$REPO" < ~/.ssh/synk_deploy
gh secret set SYNK_DB_PASSWORD     --env production --repo "$REPO"   # paste the database password
gh secret set SYNK_ADMIN_PASSWORD  --env production --repo "$REPO"   # paste the admin password

gh secret set SITE_SSH_KEY     --env site --repo "$REPO" < ~/.ssh/synk_site
gh secret set SITE_KNOWN_HOSTS --env site --repo "$REPO" < ~/.ssh/synk_known_hosts
```

Defaults you do not need to set: `SERVER_ARCH` (amd64), `SYNK_REQUIRE_APPROVAL`
(true: new accounts wait for your approval), `SYNK_HOLD_STORAGE` (fs).

```sh
gh variable list --env production --repo "$REPO"
gh secret list   --env production --repo "$REPO"
gh variable list --env site --repo "$REPO"
gh secret list   --env site --repo "$REPO"
gh variable list --repo "$REPO"
```

Check: production shows 6 variables and 5 secrets; site shows 2 and 2; the
repository-level list includes `SYNK_DOMAIN`.

## 7. First deploy

```sh
gh workflow run deploy.yml --repo "$REPO" --ref main -f bootstrap=true
sleep 5; gh run watch --repo "$REPO"
```

It takes 20-40 minutes (server setup, Rust build, first certificates). The jobs are
"Settings and server access", "Build server image", "Deploy to the server". The build
job pushes the image to ghcr.io (`ghcr.io/rapando/synk-server`) and the server pulls it
from there by digest.

Check: all jobs are green, including the "Health check" and "Smoke test (no accounts)"
steps.

If it fails: open the failed run (`gh run view --repo "$REPO" --log-failed`) and read
the last lines; settings errors name the exact variable or secret to fix. Fix it, then
run the same command again. Re-running is safe: every step can repeat. After a failed
first deploy the server is already set up, so re-run with `-f bootstrap=false` (or omit
it); the root bootstrap is skipped anyway once `deploy` can log in.

## 8. Remove the root password

The server now refuses root and password logins, so CI no longer needs it:

```sh
gh secret delete SERVER_ROOT_PASSWORD --env production --repo "$REPO"
```

If you set `SERVER_ADMIN_SSH_KEYS`:

```sh
ssh deploy@synk.net 'docker compose -f /opt/synk/deploy/docker-compose.yml ps'
```

Check: you log in without a password and see the services running. (Keep the private
key files in `~/.ssh` safe, or move them into your password manager.)

## 9. Publish the download page

```sh
gh workflow run site.yml --repo "$REPO" --ref main
sleep 5; gh run watch --repo "$REPO"
```

Check: the run is green and `https://synk.net` shows the download page. (It needs at
least one GitHub Release to list apps.)

## 10. Check the API and admin page

```sh
curl https://api.synk.net/healthz
```

Check: it answers with a success response (HTTP 200).

Open `https://api.synk.net/admin` and log in as `admin` with your admin password. Here
you approve new accounts. This page arrives with the account-approval release; if
`/admin` returns 404, that release is not deployed yet.

## 11. Point the apps at the server

The app reads the server address at build time (`SYNK_SERVER_URL`,
`SYNK_RELAY_URL`, `SYNK_PUBLIC_DOMAIN` in `app/lib/engine/engine_start.dart`). The app
builds in GitHub Actions (`.github/workflows/build.yml`) take them from the
repository-level variable `SYNK_DOMAIN`. If you skipped it in step 6, set it now:

```sh
gh variable set SYNK_DOMAIN --body synk.net --repo rapando/synk
```

Check: `gh variable list --repo rapando/synk` shows `SYNK_DOMAIN`.

From then on, every app built by a release talks to `https://api.synk.net` and
`https://relay.synk.net` (with `synk.net` for invite links). A release build fails
with an error while `SYNK_DOMAIN` is unset; dev builds still build, with a warning,
and have no server address.

Apps downloaded before this (0.2.x) have no server address: they stop at start with
"This build has no server address" or "SYNK_SERVER_URL is not set". Replace them with
an app from a release built after `SYNK_DOMAIN` was set.

To get such a release:

- Merge any `fix:` or `feat:` change to `main`; release-please then opens (or updates)
  its release PR. Merge that PR: the release builds the apps, attaches them to the
  GitHub release, and updates the download page.
- No change to ship? Push a commit to `main` whose message has a `Release-As: x.y.z`
  footer (for example `Release-As: 0.2.2`), then merge the release PR it produces.

Check: download the new app from `https://synk.net/`, open it, and it shows
"Pick a username" instead of the start error.

## 12. Later

Automatic from now on:

- Every release redeploys the server (release tag) and updates the download page.
- Every push to `main` that changes `deploy/` or `server/` redeploys the server;
  every push that changes `site/` re-renders the page.
- Rollback: `gh workflow run deploy.yml --repo "$REPO" --ref main -f ref=v0.2.0`.
- To change a setting: change the variable or secret, then run `deploy.yml` again
  (without `bootstrap`). Never edit `.env` on the server.

Optional, see `domain.env` for the exact names: push wake-ups (Firebase,
`SYNK_FCM_PROJECT_ID` + `SYNK_FCM_SERVICE_ACCOUNT_JSON`), S3 hold storage
(`SYNK_HOLD_STORAGE=s3` + `SYNK_S3_*`), Android App Links (`SYNK_ANDROID_PACKAGE`,
`SYNK_ANDROID_CERT_SHA256`).

## 13. Troubleshooting

**Let's Encrypt does not issue a certificate** (deploy times out waiting, health check
fails). Usually DNS: `dig +short api.synk.net relay.synk.net` must print the IP from
anywhere (try `dig @1.1.1.1 +short api.synk.net`). Or port 80 is blocked: a Vultr
firewall group must allow 80/tcp and 443/tcp. Fix it, wait a few minutes, run Deploy
again. Do not retry in a tight loop: Let's Encrypt rate-limits failures.

**SSH host key mismatch** ("Host key verification failed"). The `SERVER_KNOWN_HOSTS`
value does not match the server (for example, after reinstalling the VM). Redo step 4.2,
compare the fingerprint again in the Vultr console, then set both `SERVER_KNOWN_HOSTS`
and `SITE_KNOWN_HOSTS` again from the new file. Never skip the comparison.

**Deploy or Site run is green but nothing happened** (the run prints a notice and the
build/deploy jobs are skipped). `SERVER_HOST` (production) or `SITE_HOST` (site) is
not set in that environment. Check with `gh variable list --env production --repo "$REPO"`.

**Deploy hangs while loading the image.** Older versions streamed the image over SSH
(`docker load`) and could stall for an hour. Fixed: the image is pushed to ghcr.io and
the VM pulls it by digest, with time limits (the deploy job stops after 30 minutes). The
package is public because the repository is public; to make it private later, use the
package's settings page on GitHub or `gh api` (see deploy/RUNBOOK.md §20). The deploy
still works then, because the pull uses the job token.

**"bootstrap" did nothing and the deploy login fails.** The root password secret is
missing or wrong. Set `SERVER_ROOT_PASSWORD` again and rerun step 7.
