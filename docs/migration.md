# MailShelf — Migration from Electron to Rust + Tauri 2

Status: **in progress** (branch `migration/tauri`)

## 1. Goals

- Replace the Electron/Node.js backend with a Rust backend on Tauri 2.
- Keep the existing React + TypeScript + Vite frontend unchanged in look and behaviour.
- Keep the local SQLite data (`mailshelf.db`), encrypted passwords and settings fully compatible with the existing Electron version.
- Reduce RAM, installer size and startup time; improve security of key storage.

## 2. Target stack

| Layer | Technology |
|---|---|
| Desktop runtime | Tauri 2 |
| Backend | Rust (`src-tauri/`) |
| Frontend | React 18 + TypeScript + Vite (unchanged) |
| Storage | SQLite via `rusqlite` (bundled, FTS5, WAL) |
| Crypto | `aes-gcm` (AES-256-GCM), OS key storage (DPAPI / Keychain / Secret Service), PBKDF2 fallback |
| Build | Cargo + `@tauri-apps/cli` |
| CI/CD | GitHub Actions |

## 3. Architecture

```text
src-tauri/src/
├── main.rs              # binary entry point
├── lib.rs               # Tauri builder, plugin registration, state wiring
├── state.rs             # AppState: DB connection + crypto key + settings
├── error.rs             # typed AppError -> serialised for the frontend
├── models.rs            # serde mirrors of shared/types.ts
├── database/
│   ├── mod.rs           # open + migrate connection
│   ├── migrations.rs    # PRAGMA user_version migrations (v1, v2 — identical SQL)
│   ├── accounts.rs      # AccountRepository
│   ├── groups.rs        # GroupsRepository
│   └── tag_rules.rs     # TagRulesRepository + scheduling date helpers
├── crypto/
│   ├── mod.rs           # init/encrypt/decrypt, key lifecycle
│   ├── win_dpapi.rs     # Windows DPAPI (compatible with Electron safeStorage)
│   ├── mac_keychain.rs  # macOS Keychain (best-effort Electron key migration)
│   └── linux_secret.rs  # Linux Secret Service (best-effort)
├── data_migration.rs    # one-time, idempotent migration from Electron userData
├── scheduler.rs         # hourly tag-rule evaluation + events
├── settings.rs          # settings.json (same schema & location semantics)
└── commands/            # Tauri commands, one module per namespace
    ├── accounts.rs
    ├── groups.rs
    ├── tag_rules.rs
    ├── settings.rs
    ├── data.rs          # import/export (dialogs + files)
    ├── app.rs           # version, openExternal, update check
    └── window.rs        # minimize/maximize/close/is_maximized
```

Concurrency model: all DB commands are `async` and run their work through
`tauri::async_runtime::spawn_blocking`, so the UI thread and tokio workers are
never blocked. A single `Mutex<Connection>` guards SQLite (WAL mode), which is
the minimal-complexity model that is correct for this app's load profile.

## 4. IPC mapping

Electron `ipcMain.handle` channels become Tauri commands; the frontend keeps the
same `api.accounts / api.groups / api.tagRules / api.settings / api.data /
api.app / api.updater / api.window` namespaces — only `src/lib/api.ts` changes.

| Electron channel | Tauri command |
|---|---|
| `accounts:getAll` | `accounts_get_all` |
| `accounts:create` | `accounts_create` |
| `accounts:update` | `accounts_update` |
| `accounts:delete` | `accounts_delete` |
| `accounts:bulkDelete` | `accounts_bulk_delete` |
| `accounts:bulkUpdateStatus` | `accounts_bulk_update_status` |
| `accounts:bulkUpdateTag` | `accounts_bulk_update_tag` |
| `accounts:getStats` / `getTags` / `getTagCounts` / `getTagsAndCounts` | `accounts_get_stats` / `accounts_get_tags` / `accounts_get_tag_counts` / `accounts_get_tags_and_counts` |
| `groups:*` | `groups_*` |
| `tagRules:*` | `tag_rules_*` |
| `settings:get` / `updateUpdates` / `updateAppearance` | `settings_get` / `settings_update_updates` / `settings_update_appearance` |
| `data:export` / `exportCSV` / `import` | `data_export` / `data_export_csv` / `data_import` |
| `app:getVersion` / `openExternal` / `checkForUpdates` | `app_get_version` / `app_open_external` / `app_check_for_updates` |
| `window:*` | `window_minimize` / `window_maximize` / `window_close` / `window_is_maximized` |
| `tagRules:applied` (event) | Tauri event `tagRules:applied` |
| `updater:*` events | Tauri events `updater:update-available`, `updater:update-not-available`, `updater:download-progress`, `updater:update-downloaded`, `updater:error` |

All input validation from `electron/ipc/validators.ts` and the per-module
validators is re-implemented in Rust (`commands/*` + `models.rs` deserialization
guards). The frontend is never trusted.

## 5. SQLite

- `rusqlite` with the `bundled` feature (FTS5 enabled), WAL, `foreign_keys=ON`,
  `synchronous=NORMAL` — identical pragmas to the Electron version.
- Migrations use `PRAGMA user_version` with the exact same v1/v2 SQL, so an
  existing `mailshelf.db` opened by the Tauri build requires **no schema change**.
- FTS5 search + LIKE fallback, bulk operations in transactions — same semantics.
- The DB file is never recreated on update; the app opens the migrated copy in
  place (see §7).

## 6. Encryption & key migration

Existing format (must be preserved):

- `master.key` — 32-byte key, base64-encoded, protected by Electron `safeStorage`.
- Encrypted passwords — `base64(iv12):base64(authTag16):base64(ciphertext)`,
  AES-256-GCM. Empty values are stored as `''`; legacy plaintext passes through.
- Keychain-less installs protect the master key with a **random** 32-byte
  `master.key` (file mode 0600). The old PBKDF2-HMAC-SHA256(appName:machineId,
  salt.bin, 200k, 32) derivation is reproduced **only** to decrypt pre-existing
  `salt.bin` data written by Electron; it never protects newly created data.

Tauri strategy per platform:

| Platform | Strategy |
|---|---|
| **Windows** | Electron `safeStorage` = DPAPI (current user). DPAPI blobs are readable by any process of the same user, so the Tauri build decrypts the existing `master.key` directly via `CryptUnprotectData` and re-protects new keys the same way. **Seamless migration, no data loss.** |
| **macOS** | A random wrap key stored in the login keychain protects `master.key`. Electron-created `master.key` blobs are **not** compatible (they were DPAPI-wrapped on Windows), so an existing macOS Electron install generally cannot be opened seamlessly — the user re-enters passwords. Nothing is deleted or regenerated on failure. **Best-effort; not verified on real macOS hardware.** |
| **Linux** | The freedesktop **Secret Service** (GNOME Keyring / KWallet) is integrated via the `keyring` crate (zbus backend, `crypto/linux_secret.rs`): a random wrap key lives in the secret store and wraps `master.key` — same pattern as macOS. If no Secret Service provider is reachable, a **fresh install is explicitly refused** (`CryptoInitResult::NoProtection`, event `app:no-secure-storage`) instead of silently writing an unprotected key; existing random `master.key` (0600) files and legacy `salt.bin` data stay readable. File-mode creation only happens with the loud, per-user opt-in `MAILSHELF_ALLOW_INSECURE_KEY=1` — a 0600 plaintext key is **not** equivalent to DPAPI and is logged as a downgrade. **Not runtime-tested on a live Linux desktop yet** (compile-checked for `x86_64-unknown-linux-gnu` incl. the Secret Service arms; CI builds the AppImage but cannot exercise D-Bus). |

Hard rules honoured:

- A key is never deleted or regenerated on a decrypt failure.
- "No key", "keychain unavailable" and "data corrupted" are distinct states.
- No silent security downgrade: where no OS secret store exists, MailShelf
  refuses to create an unprotected key rather than quietly falling back to one
  (the `MAILSHELF_ALLOW_INSECURE_KEY=1` opt-in is explicit and logged).
  A user-passphrase-protected key mode was considered as the alternative but
  deferred: it needs a new unlock UI and a per-session key lifecycle, whereas
  the refusal path keeps the guarantee with no half-tested crypto surface.
- The PBKDF2 fallback reproduces the exact Electron derivation (same salt file,
  same input string, same iteration count), so fallback-protected data stays
  readable; it is never used silently when the OS store is available.
- Decrypted passwords are never logged. `decrypt` returns a typed
  `DecryptOutcome` (`Absent` | `Value` | `Unreadable`) so a decryption failure is
  never mistaken for an empty password and cannot overwrite stored ciphertext —
  stricter than the Electron `None`-on-any-failure behaviour.
- Plaintext passwords are not sent with the account list; the renderer fetches a
  single password on demand via the `accounts_reveal_password` command.

## 7. User-data migration

On first Tauri launch:

1. Detect the legacy Electron `userData` dir
   (`%APPDATA%/MailShelf`, `~/Library/Application Support/MailShelf`,
   `~/.config/MailShelf`).
2. If the Tauri DB does not exist yet and a legacy `mailshelf.db` is found:
   - open the legacy DB read-only and `VACUUM INTO` the new location (atomic,
     consolidates WAL, never mutates the source);
   - copy `settings.json` and `master.key`/`salt.bin` as applicable;
   - write a `migration.marker` recording the outcome.
3. The legacy directory is **left untouched** — it is the backup. Nothing is
   deleted until the user removes the old app manually.
4. The migration is idempotent and crash-safe: every step is re-runnable and
   verified before the marker is written.

## 8. Scheduler / Tag Rules

- Ported 1:1: `after_days`, `day_of_month`, `day_of_week`, tag/group/all
  filters, catch-up logic, forced run, startup run, hourly tick.
- UTC throughout; the date helpers are covered by ported unit tests
  (`parse_db_date`, `last_occurrence_day_of_month`, `last_occurrence_day_of_week`).
- The scheduler runs as a Tauri-managed task and emits `tagRules:applied`
  only when accounts were actually updated. Rule evaluation is serialised
  through the same DB mutex, so concurrent runs cannot conflict.

## 9. Import / Export

- Same JSON/CSV formats (`{version: 1, accounts: [...]}`, same CSV headers).
- 50 MB file limit, 100k account limit, full validation before any DB write,
  single transaction for import, fresh UUIDs for imported rows.
- CSV export gains formula-injection protection (leading `= + - @` values are
  quoted and prefixed), which the Electron version lacked.
- File dialogs via `tauri-plugin-dialog`; long operations run off the UI thread.

## 10. Updater

- Uses the **official** `tauri-plugin-updater`. The Rust code builds the update
  manifest endpoint from the user's channel setting (`updater.rs::endpoint_for`):
  stable → `…/releases/latest/download/latest.json`,
  beta → `…/releases/download/beta/beta.json` (rolling `beta` tag maintained by
  the release workflow).
- **Signature verification is mandatory and cannot be disabled**: every
  downloaded installer is verified against the minisign public key embedded in
  `tauri.conf.json` (`plugins.updater.pubkey`) before installation, and
  endpoints are HTTPS-only. `bundle.createUpdaterArtifacts = true` makes the
  build itself fail if no signing key is supplied.
- Frontend contract unchanged: the same `updater:*` events drive `UpdateModal`;
  "Install" now downloads (with `updater:download-progress`), verifies and runs
  the signed installer instead of opening the release page.
- On Windows the NSIS installer runs in `passive` mode and relaunches the app.
  On macOS/Linux the verified payload is applied in place and the user
  relaunches manually (documented UX limitation, not a security gap).
- Signing key procedure (temp test key currently embedded — **must** be
  replaced before a public release): see [`SIGNING.md`](./SIGNING.md), which
  also documents how existing Electron users transition (the Electron
  `electron-updater` feed is incompatible, so the move to Tauri is a one-time
  manual install; data migrates automatically per §7).

## 11. Security configuration

- `tauri.conf.json`: strict CSP, no remote content, `decorations: false` custom
  title bar, window size constraints identical to Electron.
- Capabilities are minimal: window controls, dialogs, opener (URL allowlist:
  `https://github.com/**`), events. No filesystem, shell or process access is
  exposed to the frontend.
- `app:openExternal` still only allows `https://github.com/` URLs, enforced in
  Rust through the opener plugin allowlist.

## 12. Testing

Ported to Rust (inline `#[cfg(test)]` modules across `src-tauri/src/`):

- crypto round-trip, format, tamper cases, legacy passthrough;
- migrations: fresh DB, idempotency, legacy DB upgrade;
- scheduler date math;
- tag-rule firing guards;
- plus new: CRUD, FTS5 search, bulk ops, import/export, invalid IPC input,
  legacy DB compatibility, interrupted/repeated data migration.

The existing vitest suite (`tests/unit/*`) is kept as the behavioural
specification of the legacy `electron/` reference implementation. It is fully
isolated from the product: `electron/` is excluded from `tsconfig.json` and
from the Vite/Tauri build, no release workflow runs vitest, and the shipped
dependencies contain nothing from it (`uuid` lives in devDependencies only).
The production test suite is the Rust one (`cargo test` in `src-tauri/`).
See [`tests/README.md`](../tests/README.md).

## 13. Risks & known limitations

1. **macOS/Linux key migration is best-effort** — if the Electron keychain item
   cannot be read, the user gets a warning and must re-enter passwords (data is
   never destroyed; the legacy app remains available for manual key export).
   The Linux Secret Service backend is integrated and compile-verified for
   `x86_64-unknown-linux-gnu`, but **not yet exercised on a live Linux desktop
   with a running keyring provider** — no platform-compatibility claim is made
   until that manual test passes.
2. **Updater relaunch on macOS/Linux is manual** — the update is downloaded,
   signature-verified and applied in place, but the user must restart the app
   (Windows relaunches automatically; see §10).
3. Electron users on old versions cannot auto-update into the Tauri build; the
   release notes must instruct them to install the new build manually (see
   `SIGNING.md` — transition section).
4. The public key currently embedded in `tauri.conf.json` is a **temp test
   key**; releases signed with its private half must not be published to end
   users (`SIGNING.md`).
5. FTS5 availability depends on the bundled SQLite build config — verified by
   a dedicated test during CI.

## 14. Completion criteria

- App runs on Tauri with all features intact; frontend unchanged visually.
- Existing `mailshelf.db` + `master.key` migrate safely (Windows: seamless).
- Rust test suite green; vitest suite green; production builds verified.
- Electron removed from the primary runtime; remaining transition tooling and
  limitations documented here.