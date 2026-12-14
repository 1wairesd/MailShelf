# Test layout

This directory contains the **legacy Electron reference test suite** only.

- These vitest tests (`tests/unit/*`) exercise the frozen `electron/` TypeScript
  implementation, which is kept solely as a behavioural specification for the
  Tauri migration. Nothing here is part of the shipped application:
  `electron/` is excluded from `tsconfig.json` (app typecheck) and from the
  Vite/Tauri production build, and no release workflow step runs these tests.
- The **production test suite is in Rust**: `cd src-tauri && cargo test`
  (ported equivalents of every case here, plus the migration/crypto/startup
  suites). CI gates are the Rust suite, clippy and `tsc --noEmit` for `src/`.
- The suite runs under plain Node with `electron` aliased to
  `tests/mocks/electron.ts` (see `vitest.config.ts`).

Run the legacy suite explicitly with `npm test` while the transition window is
open; it will be removed together with `electron/` once the migration ships and
the reference period ends.
