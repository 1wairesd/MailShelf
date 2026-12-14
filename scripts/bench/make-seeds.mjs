#!/usr/bin/env node
// Build startup-benchmark seed profiles at 0 / 100 / 1000 / 10000 accounts by
// copying the 10k reference DB + key and trimming the accounts table. FTS rows
// are left as-is (search is not part of the startup measurement); list render is
// driven purely by the accounts table.
//
//   node scripts/bench/make-seeds.mjs <app:tauri|electron>
import { DatabaseSync } from 'node:sqlite'
import { mkdirSync, copyFileSync, existsSync, rmSync } from 'fs'
import { join } from 'path'

const app = process.argv[2] ?? 'tauri'
if (!['tauri', 'electron'].includes(app)) {
  console.error('app must be tauri|electron'); process.exit(1)
}
const root = process.argv[3] ?? '.verify/bench'
const src = join(root, `${app}-data`, 'r1')
const srcDb = join(src, 'mailshelf.db')
if (!existsSync(srcDb)) { console.error('missing ' + srcDb); process.exit(1) }

const COUNTS = [0, 100, 1000, 10000]

function trimDb(dbPath, keep) {
  const db = new DatabaseSync(dbPath)
  try {
    if (keep === 0) {
      db.exec('DELETE FROM account_groups; DELETE FROM accounts;')
    } else {
      // Keep the first `keep` accounts by rowid; cascade-remove their group links.
      db.exec('DELETE FROM account_groups WHERE account_id NOT IN (SELECT id FROM accounts ORDER BY rowid LIMIT ' + keep + ')')
      db.exec('DELETE FROM accounts WHERE rowid NOT IN (SELECT rowid FROM accounts ORDER BY rowid LIMIT ' + keep + ')')
    }
    db.exec('PRAGMA wal_checkpoint(TRUNCATE);')
    const n = db.prepare('SELECT COUNT(*) AS n FROM accounts').get().n
    return n
  } finally {
    db.close()
  }
}

for (const c of COUNTS) {
  const outDir = join(root, `${app}-seeds`, String(c))
  if (existsSync(outDir)) rmSync(outDir, { recursive: true, force: true })
  mkdirSync(outDir, { recursive: true })
  copyFileSync(srcDb, join(outDir, 'mailshelf.db'))
  copyFileSync(join(src, 'master.key'), join(outDir, 'master.key'))
  const got = trimDb(join(outDir, 'mailshelf.db'), c)
  console.log(`${app} seed ${String(c).padStart(5)} -> accounts=${got} @ ${outDir}`)
}
