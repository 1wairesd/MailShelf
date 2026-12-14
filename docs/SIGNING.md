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

## Keys in the repo today

There are two throwaway, non-production minisign keys and it is important not to
confuse them:

1. **Temp build key** (`0B97671EEF6EB299`) — *currently embedded* in
   `tauri.conf.json` under `plugins.updater.pubkey`. It exists only so
   `npm run build` can produce signed artifacts while the signing pipeline is
   exercised locally. Private half: `src-tauri/keys/mailshelf-updater-temp.key`
   (git-ignored, password `mailshelf-temp-only`). **This key must be replaced with
   the production public key before any public release** — and `release.yml`
   enforces it: the "Reject test-only updater signing key" step hard-fails any tag
   whose embedded pubkey still equals this temp key, so it can never ship.

2. **Signature-test key** (`929FE1FD8D042AEE`) — committed *public* at
   `src-tauri/tests/fixtures/updater/test-key.pub`, alongside the fixture signature
   `payload.bin.sig` produced by the real `tauri signer sign` tool. It is used only
   by `src-tauri/tests/updater_signature.rs`, which reads **this fixture key, never
   `tauri.conf.json`**. That decoupling guarantees: (a) swapping the production key
   into the shipped app can never break `cargo test`, and (b) normal CI needs **no
   production private key**. This key is a permanent test fixture — do **not**
   replace it when you rotate production keys. Regenerate it only via the steps in
   the test's module header (its private half stays under git-ignored
   `src-tauri/keys/`).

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

The chain has two independent, self-contained checks — neither needs a production
private key in CI:

1. **Signature matrix (`cargo test`).** `src-tauri/tests/updater_signature.rs`
   reproduces the exact `minisign-verify` path the shipped updater uses, but against
   the committed **test** key — so it stays green no matter which production key is
   embedded and needs no secret. Keep it green:

   ```sh
   cd src-tauri && cargo test --test updater_signature
   ```

2. **Real-artifact gate (`verify-update-signature.mjs`).** Once you have actual
   signed build output, confirm it verifies against the *production* public key
   baked into `tauri.conf.json`. This is the same command `release.yml` runs before
   it is allowed to publish, so it uses **only the public key** (never a private
   key):

   ```sh
   # build signed installers with the strict production config + production key
   npx tauri build --config src-tauri/tauri.prod.conf.json
   node scripts/verify-update-signature.mjs \
     --dir src-tauri/target/release/bundle/nsis \
     --require windows-x86_64
   ```

   It exits non-zero if any artifact's signature does not verify against the
   embedded key, if a required platform is missing, or if an unexpected-platform
   artifact slipped in.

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

## Release build & publication safety gates

`release.yml` is hardened so a mis-configured or partially-failed build can never
become a public release:

- **Strict production CSP on every artifact.** The local `npm run build` /
  `npm run dist` scripts *and* the CI builds all run
  `tauri build --config src-tauri/tauri.prod.conf.json`, which layers the
  production CSP over the permissive dev default. A release built without that flag
  is not what CI produces, and CI will not produce unsigned/published output that
  way.
- **Test-key guard.** Before anything builds, the workflow rejects a
  `tauri.conf.json` that still embeds the temp build key (see *Keys in the repo
  today*).
- **Build-success gate.** The Publish job runs `if: needs.build.result == 'success'`,
  so a failed or missing platform build creates **no** release at all (not even a
  draft) — packaging failures cannot accidentally publish.
- **Independent signature verification before publishing.** After downloading the
  artifacts the Publish job runs
  `node scripts/verify-update-signature.mjs --dir artifacts --require windows-x86_64`
  using **only** the embedded public key. It fails the job — before any asset is
  uploaded — unless every required artifact's signature verifies, every required
  platform is present, and no unexpected-platform artifact is included. The release
  is created `draft: false` only after this gate passes.
- **Windows-first rollout.** The matrix currently builds/publishes Windows only
  (`--require windows-x86_64`), so the updater manifest contains exactly
  `windows-x86_64`. The Linux and macOS matrix entries are commented out in
  `release.yml` until their runtime and 1.x→2.0 migration paths are validated;
  re-enabling one means uncommenting it **and** adding its platform key to the
  gate's `--require` so the manifest and the gate always agree.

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
correct manifest (and its `.sig` files) per channel. For the current Windows-first
RC the manifest lists only `windows-x86_64`; the `darwin-*`/`linux-*` keys appear
only once those platforms are re-enabled in `release.yml` (and added to the
publication gate's `--require`).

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
