# Versioning and releases

Synk has one semver version for the whole project (engine, server, app). Commit
messages decide it; [release-please](https://github.com/googleapis/release-please)
applies it. Nobody edits version numbers by hand.

## Commit messages

Every commit on `main` (and every PR title, which becomes the squash-merge message)
is a [Conventional Commit](https://www.conventionalcommits.org/):

```
<type>[(scope)][!]: <description>

[body]

[footers, e.g. BREAKING CHANGE: <what breaks>]
```

Types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`, `chore`,
`revert`, `style`. Scope is optional, lower-case (`core`, `server`, `app`, …).

| Commit | Bump | Example from 0.3.1 | Changelog section |
|---|---|---|---|
| `fix:` | patch | 0.3.2 | Bug Fixes |
| `perf:` | patch | 0.3.2 | Performance |
| `feat:` | minor | 0.4.0 | Features |
| any type with `!`, or a `BREAKING CHANGE:` footer | major | 1.0.0 | ⚠ BREAKING CHANGES |
| `refactor`, `docs`, `test`, `build`, `ci`, `chore`, `style` | none on their own | — | hidden |

Breaking changes bump the major version even before 1.0 (`bump-minor-pre-major` and
`bump-patch-for-minor-pre-major` are `false` in `release-please-config.json`).

Checks: `.github/workflows/commitlint.yml` lints every PR commit and the PR title
(`commitlint.config.mjs`). Locally, `just install-hooks` installs
`scripts/git-hooks/commit-msg`, a shell check with the same types (no Node needed).

## Where the version lives

- `.release-please-manifest.json` — the current released version; the one source of truth.
- Copied by release-please into lines marked `x-release-please-version`: the root
  `Cargo.toml` `[workspace.package] version` (so `synk_core::engine_version()` reports
  it through `CARGO_PKG_VERSION`) and `app/pubspec.yaml` `version:`. It also updates the
  workspace crates' versions in `Cargo.lock` so `--locked` builds keep working.
- `pubspec.yaml` holds `x.y.z` without `+build`: the build number is passed at build
  time. Local builds get build number 1.

## How a release happens

1. Conventional commits land on `main`.
2. `.github/workflows/release.yml` runs release-please, which opens or updates one
   release PR titled `chore(main): release x.y.z` with the version bump and the new
   `CHANGELOG.md` entry. The same run makes a dev build (below).
3. Review and merge the release PR when you want to ship.
4. On that push, release-please tags `vx.y.z` and creates the GitHub Release with the
   changelog entry as notes.
5. The same workflow builds the app from the tag and attaches
   `Synk-x.y.z-macos-arm64.zip` and `Synk-x.y.z-android.apk` to the Release.
6. Its `site` job then copies both files to the server and updates the public
   download page (below, "Download site"). The repository is private, so that page,
   not the GitHub Release, is where testers download the app.
7. Its `server` job redeploys the production server from the release tag
   (`.github/workflows/deploy.yml`: build `synk-server:x.y.z`, copy it to the VM,
   `docker compose up`, health check; below, "Server deploy"). It runs in parallel
   with the app build and does not depend on it.

Builds (`.github/workflows/build.yml`, a reusable workflow) pass:

- `--build-name=x.y.z` — the release version; for dev builds the version in the
  manifest (the last release). It stays plain `x.y.z` because macOS
  `CFBundleShortVersionString` accepts only up to three integers.
- `--build-number=<github.run_number of release.yml>` — the Android `versionCode` and
  macOS `CFBundleVersion`. Release and dev builds both run inside `release.yml`, so the
  number only grows and a newer APK always installs over an older one. A manual run of
  `build.yml` uses its own counter; do not ship those to testers.

Dev builds (every push to `main` that is not a release) are workflow artifacts named
`Synk-x.y.z-dev.<run_number>+<short sha>-…`, kept 14 days; they are not attached to a
Release. Their APKs are debug-signed (no release key, see "Android signing"), so they
do not install over a release build; give testers release builds only.

## Forcing a version

Add a `Release-As:` footer to a commit on `main` (an empty commit is fine):

```
git commit --allow-empty -m "chore: release 1.0.0" -m "Release-As: 1.0.0"
```

The next release PR then proposes exactly that version. Use it for the first 1.0.0,
or to correct a wrong bump. To fix the notes of an open release PR, edit its body or
amend the commits' messages before merging.

## Android signing

Android only installs an update over an APK signed with the same key, and uninstalling
deletes the Keystore device key and with it the identity (no recovery). So every APK
given to testers must be signed with one long-lived release key (security review L7).

`app/android/app/build.gradle.kts` signs release builds with the keystore named in
`app/android/key.properties` when that file exists. Without it the release APK is
signed with the machine's debug key and Gradle prints `WARNING: … the release APK is
DEBUG-SIGNED`; such an APK cannot update one built on another machine or CI run.
`key.properties`, `*.jks`, and `*.keystore` are git-ignored: never commit them.

Create the key once and keep the keystore and passwords somewhere safe (a password
manager); losing them means testers must uninstall and re-register:

```
keytool -genkeypair -v -keystore ~/synk-release.jks -storetype PKCS12 \
  -keyalg RSA -keysize 4096 -validity 10000 -alias synk
```

Local release builds: create `app/android/key.properties` (`storeFile` is relative to
`app/android`, or absolute):

```
storeFile=/Users/<you>/synk-release.jks
storePassword=<store password>
keyAlias=synk
keyPassword=<key password>
```

With a PKCS12 keystore the key password is the store password.

CI: add four secrets (below). Only release builds use them (security review F-2):
`release.yml` passes them to `build.yml` with `sign: true`, whose `android-release`
job writes the keystore and `key.properties` into the runner right before
`flutter build apk` and deletes both right after it (`if: always()`). If any is
missing the release build still succeeds, debug-signed, with a warning annotation.
Dev builds (every push to `main` that is not a release) and manual `build.yml` runs get
no secrets: their APKs are debug-signed and cannot update an installed release. The
third-party actions in the Android jobs (`Swatinem/rust-cache`,
`subosito/flutter-action`) are pinned by commit SHA; to update one, look up the new
tag's commit (`gh api repos/<owner>/<repo>/git/ref/tags/<tag>`, and dereference an
annotated tag with `gh api repos/<owner>/<repo>/git/tags/<sha>`) and keep the version
comment in step.

**Owner action: move the secrets into a protected environment.** Repository secrets
reach any workflow run on any branch by anyone with write access (a changed workflow
on a pushed branch can read them). Create a GitHub Environment named `release`
(Settings → Environments), limit its deployment branches and tags to `main` and `v*`,
add yourself as a required reviewer, add the four secrets there, and delete the
repository secrets. The `android-release` job in `build.yml` already sets
`environment: release`; environment secrets take precedence over the ones the caller
passes. Until you do this, note that GitHub creates an environment named in a workflow
automatically on the first run that uses it, **without any protection rules**: the
first release build after this change creates `release` unprotected, and the secrets
remain repository secrets until you move them.

| Secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | `base64 -i ~/synk-release.jks` (one line) |
| `ANDROID_KEYSTORE_PASSWORD` | the store password |
| `ANDROID_KEY_ALIAS` | `synk` (the `-alias` above) |
| `ANDROID_KEY_PASSWORD` | the key password |

Check a downloaded APK's signer with `apksigner verify --print-certs Synk-….apk`; the
SHA-256 digest must match `keytool -list -v -keystore ~/synk-release.jks`.

## Download site

`https://<domain>/` is a one-page download site served by the project's own Caddy
from `/srv/synk-site` on the server (deploy/RUNBOOK.md §19). Sources: `site/`
(`template.html`, `site.css`, `site.js`, `fonts/`, the two app screenshots, the icons rendered from
`assets/brand/` by `scripts/brand/render-icons.sh`, `build.py`, `deploy.sh`). Preview
it locally with `just site-preview`; test `build.py` with
`python3 -m unittest discover -s site`.

What a release does (`release.yml`, job `site`, after `attach`):

1. Checks out the release tag and runs the `build.py` tests.
2. `site/deploy.sh <version> always`: if the `site` environment has no `SITE_HOST`,
   prints a notice and stops (the job succeeds).
3. Lists `downloads/` on the server and reads `downloads/manifest.json` (none yet:
   starts a new one). Versions whose files are missing there are dropped from it.
4. `gh release download v<version>` (the two app files), then `build.py add`: sizes,
   SHA-256, the date from `CHANGELOG.md`; keeps the newest 5 versions.
5. `build.py render`: `index.html` for the newest version, with its `CHANGELOG.md`
   section as "Changes in <version>" and up to 4 earlier versions.
6. Uploads with rsync over SSH, in this order: the version's two files (appearing
   together), `site.css`/`site.js`/`fonts/`/screenshots/icons, `manifest.json`, `index.html`; then
   deletes version directories no longer in the manifest. The page never links to a
   file that is not there yet.

`site.yml` re-renders and redeploys the page for the latest release (or the `version`
input) when `site/**` changes on `main`, or from Actions -> Site -> Run workflow. It
reuses the files on the server and downloads them again only if that version's
directory or manifest entry is missing; if the latest release has no files attached
yet, it leaves the deploy to `release.yml`. Both jobs share one concurrency group, so
deploys never overlap.

Setup, once (after deploy/RUNBOOK.md §19 steps 1-4 created the `synk-site` account
and key). Run on your Mac in the repository, with `gh` logged in as the owner:

```sh
REPO=rapando/synk

# 1. Environment `site`, deployable only from main (release.yml and site.yml run there).
echo '{"deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}' \
  | gh api -X PUT "repos/$REPO/environments/site" --input -
gh api -X POST "repos/$REPO/environments/site/deployment-branch-policies" -f name=main -f type=branch

# 2. The deploy key (private half of ~/.ssh/synk-site-deploy).
gh secret set SITE_SSH_KEY --env site --repo "$REPO" < ~/.ssh/synk-site-deploy

# 3. The server's host key, for the exact name in SITE_HOST (domain or IP; with a
#    SITE_PORT other than 22, `ssh-keyscan -p <port>` writes the [host]:port form).
ssh-keyscan -t ed25519 example.com > /tmp/synk-site-known-hosts
ssh-keygen -lf /tmp/synk-site-known-hosts   # must equal, on the VM: ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
gh secret set SITE_KNOWN_HOSTS --env site --repo "$REPO" < /tmp/synk-site-known-hosts
rm /tmp/synk-site-known-hosts

# 4. Where to deploy. SITE_HOST is the switch: while it is unset, deploys are skipped.
gh variable set SITE_USER --env site --repo "$REPO" --body synk-site
gh variable set SITE_HOST --env site --repo "$REPO" --body example.com
# Optional, only if sshd listens on another port:
# gh variable set SITE_PORT --env site --repo "$REPO" --body 2222

# 5. First deploy (the latest release), then open https://example.com/
gh workflow run site.yml --repo "$REPO"
```

`SITE_HOST` may be the VM's IP address before DNS is set up; the page itself is
served only on `https://<domain>/` (Caddy's apex site). The key is used only by
`site/deploy.sh`, which writes it to a temporary file that is deleted when the script
exits; it never reaches the log. To rotate the key, make a new pair, re-run
`deploy/scripts/site-user-setup.sh` with the new public key, and update
`SITE_SSH_KEY`. Until step 1 is done, the first release after this change creates the
`site` environment by itself, without the branch rule; the secrets are only ever
added to it in steps 2-3.

## Server deploy

`.github/workflows/deploy.yml` (environment `production`) builds the server image and
deploys it to the VM: after every release (called by `release.yml` with the tag, image
tag `x.y.z`), on every push to `main` that changes `deploy/` or `server/` (image tag
`sha-<commit>`), and from Actions -> Deploy -> Run workflow (`bootstrap` for a new VM;
`ref` = a release tag to roll back to). On a new VM it first bootstraps it as root
(users, firewall, Docker, SSH hardening). Until the `production` environment has
`SERVER_HOST`, it prints a notice and succeeds. Every variable and secret, with sample
values and the `gh` commands to set them, is in `domain.env`; the full description is
deploy/RUNBOOK.md §20 "Deploying with GitHub Actions". Its secrets are `production`
environment secrets, so `release.yml` passes none.

The image is built on the runner and pushed to `ghcr.io/rapando/synk-server:<tag>`
(`packages: write` on the build job only, which `release.yml`'s `server` job must also
grant). The VM then pulls it by digest, logging in with the deploy job's own
`GITHUB_TOKEN` (`packages: read`, passed over SSH stdin and logged out right after);
nothing large travels over SSH. The package is public because the repository is public;
it can be made private later in the package settings (the deploy keeps working, as the
pull uses the job token).

## GitHub settings the owner must set

- Settings → Actions → General → Workflow permissions: **Allow GitHub Actions to create
  and approve pull requests** (release-please opens its PR with `GITHUB_TOKEN`).
- Optional: a secret `RELEASE_PLEASE_TOKEN` (fine-grained PAT or GitHub App token with
  contents, pull requests, and issues write). PRs opened with the default
  `GITHUB_TOKEN` do not start other workflows, so CI and commitlint will not run on the
  release PR without it; if branch protection requires those checks, set this secret.
- Settings → General → Pull requests: allow squash merging and set the default commit
  message to **Pull request title** (so the linted title becomes the commit).
- If `main` is protected, add **Commit messages / PR commits** and **PR title** as
  required checks.

## Self-hosted Mac runner

The repository is private, so GitHub-hosted runners cost Actions minutes, and macOS
minutes run out fastest. The macOS jobs (`ci.yml` "Flutter goldens (macOS)",
`build.yml` "macOS arm64 app", `update-goldens.yml`) can therefore run on the owner's
Mac as a self-hosted runner. The Linux jobs stay on GitHub-hosted runners.

The repository variable `MACOS_RUNNER` picks the runner for those three jobs:

| `MACOS_RUNNER` | Runs on |
| --- | --- |
| unset | `macos-26` (GitHub-hosted) |
| `["self-hosted","macOS","ARM64"]` | the owner's Mac |
| a plain label, e.g. `macos-26` (no quotes) | that runner |

The value is either a JSON array of labels or one bare label. On a self-hosted runner
the jobs do not run `sudo`, do not change the selected Xcode (they print
`xcodebuild -version` and fail if it is older than 26), do not download Flutter or Rust
(they use the Flutter and rustup already on the runner's `PATH`; a Flutter version other
than `FLUTTER_VERSION` gives a warning), and skip `rust-cache`. They write only inside
the runner's work directory, apart from the shared caches `~/.pub-cache`,
`~/.cargo/registry` and the CocoaPods cache, which are kept and reused. Every macOS job
checks for 15 GiB free first and deletes `target/`, `app/build/`,
`app/.dart_tool/build/`, cargokit's build directories and the zipped app at the end,
whether it passed or failed, then prints `df -h .`.

**Disk:** about 15 GiB free while a release build runs (it peaks at 12–15 GiB), about
5 GiB steady (the runner plus the shared caches).

**Security:** never attach a self-hosted runner to a public repository: a pull request
from a fork could run its code on the Mac. `rapando/synk` is private, so this is
acceptable. If the repository ever becomes public, remove the runner first (below) or
restrict it to trusted workflows.

### Register the Mac

On the Mac, logged in as the owner, with `gh` logged in as the owner. Run it from a
terminal where `flutter`, `rustup`/`cargo`, `pod` and `xcodebuild` all work: `config.sh`
saves the current `PATH` into `~/actions-runner/.path`, and the service uses that.
The pinned Rust toolchain (`rust-toolchain.toml`) and its `aarch64-apple-darwin` target
must already be installed (`rustup show` in the repository installs them).

```sh
# 1. The latest runner release and its checksum (from the release notes).
TAG="$(gh api repos/actions/runner/releases/latest --jq .tag_name)"   # e.g. v2.338.2
VER="${TAG#v}"
FILE="actions-runner-osx-arm64-${VER}.tar.gz"
SHA="$(gh api repos/actions/runner/releases/latest --jq .body \
  | sed -n 's/.*<!-- BEGIN SHA osx-arm64 -->\([0-9a-f]\{64\}\)<!-- END SHA osx-arm64 -->.*/\1/p')"

# 2. Download, verify, extract into ~/actions-runner.
mkdir -p ~/actions-runner && cd ~/actions-runner
curl -fsSLO "https://github.com/actions/runner/releases/download/${TAG}/${FILE}"
echo "${SHA}  ${FILE}" | shasum -a 256 -c -   # must print: OK
tar xzf "$FILE" && rm "$FILE"

# 3. Register with the repository (the token is valid for one hour).
TOKEN="$(gh api -X POST repos/rapando/synk/actions/runners/registration-token --jq .token)"
./config.sh --url https://github.com/rapando/synk --token "$TOKEN" \
  --labels macOS,ARM64 --name synk-mac --unattended

# 4. Run it as a login service (a LaunchAgent: it runs while you are logged in).
./svc.sh install && ./svc.sh start
./svc.sh status

# 5. It must show "synk-mac online" (Idle in Settings -> Actions -> Runners).
gh api repos/rapando/synk/actions/runners --jq '.runners[] | "\(.name) \(.status)"'

# 6. Send the macOS jobs to it.
gh variable set MACOS_RUNNER --body '["self-hosted","macOS","ARM64"]' --repo rapando/synk
```

The runner adds the `self-hosted` label itself (and `macOS`/`ARM64` on its own too);
`--labels` makes them explicit. It runs one job at a time, so macOS jobs queue while
another one runs. Keep the Mac awake and logged in while jobs are expected. Then
regenerate the goldens once on the Mac ("Refreshing goldens" below).

### Switch back, stop, or remove

```sh
# Back to GitHub-hosted macos-26 (no code change):
gh variable delete MACOS_RUNNER --repo rapando/synk

# Stop the service for a while / start it again:
cd ~/actions-runner && ./svc.sh stop
cd ~/actions-runner && ./svc.sh start

# Remove the runner for good:
cd ~/actions-runner
./svc.sh stop && ./svc.sh uninstall
./config.sh remove --token "$(gh api -X POST repos/rapando/synk/actions/runners/remove-token --jq .token)"
cd ~ && rm -rf ~/actions-runner
```

Delete `MACOS_RUNNER` before removing the runner, or macOS jobs wait for a runner that
no longer exists. After switching runners, regenerate the goldens on the new one.

## Refreshing goldens

Goldens are generated on CI's macOS runner (`macos-26`, or the runner named by the
`MACOS_RUNNER` variable) and compared exactly in the `Flutter goldens (macOS)` job of
`ci.yml`. Text rasterises slightly differently on other macOS versions, so do not
commit goldens made on a local Mac.

**When the runner changes** (for example `MACOS_RUNNER` is set to the self-hosted Mac,
or deleted again), the committed goldens were made on the old runner's macOS and the
golden job fails. Regenerate them once with **Update goldens** on the new runner (set
`MACOS_RUNNER` first, so the workflow runs there), then commit them as below. Updating
the Mac's macOS or Flutter has the same effect.

1. Actions → **Update goldens** → Run workflow, on the branch with the UI change.
2. Download the `goldens` artifact from the run. Its paths are relative to `app/`
   (`test/goldens/…`, `test/screens/goldens/…`).
3. Unzip it into `app/` (e.g. `unzip -o goldens.zip -d app`), review the image
   diffs, and commit.

Locally, on a macOS that differs from CI's, either skip goldens
(`flutter test --exclude-tags golden`) or allow a small tolerance (see
`app/test/flutter_test_config.dart`):

```sh
cd app
SYNK_GOLDEN_TOLERANCE_PERCENT=0.5 flutter test --tags golden
```
