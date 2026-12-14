#!/usr/bin/env electron
/**
 * Electron-side operations benchmark for the §3 comparison. Runs inside the
 * real Electron 33 runtime (main process, no window) so better-sqlite3 loads
 * against the correct ABI and safeStorage uses genuine DPAPI/os_crypt — the
 * same code paths the shipped legacy app used.
 *
 * Launched by the Tauri repo (NOT the worktree):
 *   <worktree>\node_modules\.bin\electron.cmd ..\..\scripts\bench\electron-ops-bench.cjs ^
 *     --worktree <worktreeDir> --dir <benchDataDir> --json <synth.json> --out <result.json>
 *
 * Mirrors src-tauri/src/bench.rs op-for-op (same DB service, same data).
 */

const { app } = require('electron')
const fs = require('fs')
const path = require('path')

function arg(name) {
  const i = process.argv.indexOf(`--${name}`)
  if (i === -1 || i + 1 >= process.argv.length) {
    console.error(`missing --${name}`)
    process.exit(2)
  }
  return process.argv[i + 1]
}

const worktree = path.resolve(arg('worktree'))
const dataDir = path.resolve(arg('dir'))
const jsonFile = path.resolve(arg('json'))
const outFile = path.resolve(arg('out'))
const run = Number(process.env.MAILSHELF_BENCH_RUN || '0')

// Isolate everything (incl. Chromium Local State / os_crypt key) inside the
// bench directory; the real %APPDATA%/MailShelf profile is never touched.
fs.mkdirSync(dataDir, { recursive: true })
app.setPath('userData', dataDir)

const nowMs = () => Number(process.hrtime.bigint() / 1000n) / 1000

async function main() {
  const { DatabaseService } = require(path.join(worktree, 'dist-electron', 'electron', 'database', 'index.js'))
  const crypto = require(path.join(worktree, 'dist-electron', 'electron', 'crypto.js'))
  const { validateCreateInput } = require(path.join(worktree, 'dist-electron', 'electron', 'ipc', 'accounts.js'))

  const ops = []
  const time = (name, fn, n) => {
    const t0 = nowMs()
    const result = fn()
    ops.push({ name, ms: +(nowMs() - t0).toFixed(3), n: n ?? null })
    return result
  }

  // 1. key init (DPAPI / safeStorage)
  const tCrypto = nowMs()
  const cryptoInit = crypto.initCrypto(dataDir)
  const cryptoMs = +(nowMs() - tCrypto).toFixed(3)

  // 2. database open + migrations
  const db = time('db_open', () => new DatabaseService(dataDir))

  // 3. import (parse + validate + single-transaction insert), same as data:import
  const parsed = JSON.parse(fs.readFileSync(jsonFile, 'utf-8'))
  const validated = time(
    'import_parse_validate',
    () => parsed.accounts.map((a, i) => {
      try { return validateCreateInput(a) } catch (e) { throw new Error(`Account #${i + 1}: ${e.message}`) }
    }),
    parsed.accounts.length,
  )
  const imported = time('import_accounts', () => db.importAccounts(validated), validated.length)

  // 4. account loading (bulk list, like accounts:getAll with no filters)
  const all = time('get_all_accounts', () => db.getAccounts(), imported)

  // 5. FTS5 search
  const found = time('fts_search', () => db.getAccounts({ search: 'invoice refund' }), imported)

  // 6. JSON export (model build + decrypt + serialize + file write)
  time('export_json', () => {
    const json = JSON.stringify({ version: 1, accounts: db.exportAccounts() }, null, 2)
    fs.writeFileSync(path.join(dataDir, 'bench-export.json'), json, 'utf-8')
  }, imported)

  // 7. bulk operations: add a tag to the first 1000 accounts, then status update
  const first1000 = all.slice(0, 1000).map((a) => a.id)
  time('bulk_update_tag_1000', () => db.bulkUpdateTag(first1000, 'bench-tag', 'add'), first1000.length)
  time('bulk_update_status_1000', () => db.bulkUpdateStatus(first1000, 'active'), first1000.length)

  // 8. groups: create 50, move 200 accounts into the first one
  const groupIds = time('create_groups_50', () =>
    Array.from({ length: 50 }, (_, i) => db.createGroup({ name: `group-${String(i).padStart(3, '0')}` }).id))
  time('move_accounts_group_200', () => db.addAccountsToGroup(groupIds[0], first1000.slice(0, 200)), 200)

  // 9. tag rules: create 20 (mixed filters), forced run over all accounts
  time('create_tag_rules_20', () => {
    for (let i = 0; i < 20; i++) {
      db.createTagRule({
        filter_type: i % 3 === 0 ? 'tag' : 'all',
        tag: i % 3 === 0 ? `tag${String(i).padStart(2, '0')}` : undefined,
        group_id: undefined,
        from_status: 'active',
        to_status: 'waiting-reset',
        trigger: 'after_days',
        trigger_value: 1 + (i % 28),
        enabled: true,
      })
    }
  })
  const fired = time('tag_rules_run_forced', () => db.runTagRulesForced().length, 20)

  fs.writeFileSync(outFile, JSON.stringify({
    app: 'electron',
    run,
    crypto_init_ms: cryptoMs,
    crypto_init_result: cryptoInit,
    ops,
    counts: { imported, search_hits: found.length, fired_rules: fired },
  }, null, 2), 'utf-8')
  console.log(`electron ops bench run ${run}: ${ops.length} ops -> ${outFile}`)

  db.close()
  app.exit(0)
}

app.whenReady().then(main).catch((e) => {
  console.error('bench failed:', e)
  app.exit(1)
})
