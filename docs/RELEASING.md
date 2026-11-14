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
Release.

## Forcing a version

Add a `Release-As:` footer to a commit on `main` (an empty commit is fine):

```
git commit --allow-empty -m "chore: release 1.0.0" -m "Release-As: 1.0.0"
```

The next release PR then proposes exactly that version. Use it for the first 1.0.0,
or to correct a wrong bump. To fix the notes of an open release PR, edit its body or
amend the commits' messages before merging.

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
