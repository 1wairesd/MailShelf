# MailShelf — Update Signing & Release Channels

This document describes how signed Tauri updates work in this repository, how to
create and store the **production** signing key, and how existing Electron users
transition to the Tauri build.

The updater is the **official** `tauri-plugin-updater`. It downloads a JSON
update manifest over HTTPS, fetches the platform installer, and verifies a
[minisign](https://github.com/jedisct1/minisign) signature against the public key
embedded in `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`) **before**
installing anything.

## Security properties (never weaken these)

- Signature verification is **mandatory**. The plugin has no "skip verification"
  switch and this app sets none. `dangerousInsecureTransportProtocol` is **not**
  enabled — endpoints are always `https`.
- `bundle.createUpdaterArtifacts = true`, so `tauri build` refuses to produce
  updater artifacts unless a private key is supplied. An unsigned release simply
  fails to build rather than shipping an unauthenticated update.
- The private signing key is **never** committed. `src-tauri/keys/`, `*.key`,
  `*.pem`, `*.p12`, `*.p8` are git-ignored.

## Current key in the repo: TEST-ONLY

The public key currently embedded in `tauri.conf.json` corresponds to a
throwaway keypair generated only to exercise the signing pipeline locally:

```
dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDBCOTc2NzFFRUY2RUIyOTkK...
```

**This key MUST be replaced with the production public key before any public
release is published.** Its private half lives at
`src-tauri/keys/mailshelf-updater-temp.key` (git-ignored) with the throwaway
password `mailshelf-temp-only`, used only so `npm run build` can produce signed
artifacts during verification. Do not reuse it, and do not publish installers
signed with it to end users.

## Creating PRODUCTION signing keys

> Run these on a trusted machine, ideally offline, and **never** inside the repo
> checkout that gets published. Do not let the private key touch git, a shared
> drive, or a developer laptop after setup.

```sh
# Prompts for a strong passphrase. Writes <name>.key (private) and <name>.key.pub.
npx tauri signer generate -w ~/secrets/mailshelf-updater.key
```

The command prints a **public key** block that looks like:

```
Public keys:
  dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDFCMkY...
```

1. Copy that printed public key (the single `dW50cnVzdGVk…` line) into
   `src-tauri/tauri.conf.json` → `plugins.updater.pubkey`, replacing the temp key
   shown above. Commit that change — the public key is safe to publish. (You can
   also recover it later from the `<name>.key.pub` file with
   `npx tauri signer sign` … or by base64-encoding the two-line pub file.)
2. Treat the **private key** (`*.key`) + its passphrase as crown jewels. If the
   private key or passphrase is lost, you can never publish an update that
   existing installs will accept, and you cannot rotate it without forcing every
   user to reinstall.

### Wiring the secrets into GitHub Actions

`.github/workflows/release.yml` reads exactly **two** repository secrets and maps
them to the environment variables `tauri build` expects
(`TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`). Create them
under **Settings → Secrets and variables → Actions → New repository secret**:

| Secret name (exact) | Value |
|---|---|
| `TAURI_UPDATER_PRIVATE_KEY` | The **entire contents** of `mailshelf-updater.key` (the private-key file), pasted verbatim including the `untrusted comment` line. |
| `TAURI_UPDATER_PRIVATE_KEY_PASSWORD` | The passphrase you typed during `tauri signer generate`. |

Notes:
- The workflow's "Require updater signing secrets" step fails the build early if
  `TAURI_UPDATER_PRIVATE_KEY` is empty, so a mis-configured repo can never ship an
  unsigned update by accident.
- Repository **variables** (Settings → Secrets and variables → Actions →
  Variables) are *not* what you want here — these must be *secrets*.
- If the org uses environment protection rules, add both secrets to the
  environment the workflow targets, or leave the workflow on repo-level secrets.

### Verify the wiring before the first real release

On a throwaway branch/tag you can confirm the whole chain without shipping to
users:

```sh
# 1. Sign a dummy file with the production private key and confirm it verifies
#    against the public key you just put in tauri.conf.json:
echo test > /tmp/probe.bin
npx tauri signer sign -f ~/secrets/mailshelf-updater.key -p '<passphrase>' /tmp/probe.bin
# 2. The in-app updater runs src-tauri/tests/updater_signature.rs (minisign
#    verify against the embedded pubkey) as part of `cargo test` — keep it green.
cd src-tauri && cargo test updater_signature
```

### Secure storage of the private key

- Store the private key in the organisation's secret manager, not in git and not
  on developer laptops.
- Provide it to CI as **two GitHub Actions secrets**:
  - `TAURI_UPDATER_PRIVATE_KEY` — the full private-key file contents.
  - `TAURI_UPDATER_PRIVATE_KEY_PASSWORD` — the passphrase.
- Keep an **offline backup** of the key + passphrase in at least two encrypted,
  geographically separate locations (e.g. an encrypted drive in a safe and a
  passphrase-protected password manager entry). Recovery depends on it.
- Restrict who can read the secrets; rotate the *public* key in the app only by
  shipping a new app version (old versions keep trusting the old key).

## Release channels

The Rust code selects the manifest URL from the user's channel setting
(`updater.rs::endpoint_for`):

| Channel | Manifest endpoint | Notes |
|---|---|---|
| stable | `…/releases/latest/download/latest.json` | GitHub resolves `latest` to the newest non-prerelease automatically. |
| beta | `…/releases/download/beta/beta.json` | A **rolling `beta` tag** that the release workflow force-moves to the newest prerelease, so a fixed URL always serves the newest beta manifest. |

A manifest looks like:

```json
{
  "version": "1.0.40",
  "notes": "Release notes…",
  "pub_date": "2026-12-14T00:00:00Z",
  "platforms": {
    "windows-x86_64": { "signature": "<contents of *.exe.sig>", "url": "…/download/v1.0.40/MailShelf_1.0.40_x64-setup.exe" },
    "darwin-aarch64": { "signature": "<*.app.tar.gz.sig>",       "url": "…" },
    "darwin-x86_64":  { "signature": "<*.app.tar.gz.sig>",       "url": "…" },
    "linux-x86_64":   { "signature": "<*.AppImage.sig>",         "url": "…" }
  }
}
```

`scripts/release.mjs` + `.github/workflows/release.yml` generate and upload the
correct manifest (and its `.sig` files) per channel.

## Platform behaviour on install

- **Windows**: `updater_install` downloads + verifies, then runs the signed
  NSIS/MSI installer (`installMode = "passive"`), which replaces the app and
  relaunches it automatically.
- **macOS / Linux**: the app bundle / AppImage is replaced in place after
  verification; the user relaunches to run the new version. This is a relaunch
  UX limitation only — the payload is fully signature-verified beforehand.

## Transitioning existing Electron users (safe path)

Electron releases used `electron-updater` with `latest*.yml` feeds and a **different
signing key**. Those artifacts are incompatible with the Tauri updater, so:

1. **An already-installed Electron app cannot auto-update into the Tauri build.**
   The two updaters do not understand each other's feeds or formats.
2. The last Electron version should surface a one-time notice pointing to the
   MailShelf releases page so users download the Tauri installer manually.
3. On first launch, the Tauri build **automatically migrates** the Electron
   database, settings and (on Windows) `master.key` — see
   [`docs/migration.md`](./migration.md) §6–§7. The legacy directory is left
   untouched as a backup.
4. From that first manual install onward, users receive **signed, in-app**
   updates through the Tauri updater.

Because a Tauri signed update is only accepted if it matches the key baked into
the installed app, ship the *first* Tauri release with the real production public
key. Otherwise early beta testers (built with the temp key) would have to
reinstall to trust the production key.
