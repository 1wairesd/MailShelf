#!/usr/bin/env node
// Inspect the seeded SQLite schema and account count.
import { DatabaseSync } from 'node:sqlite'
const dbPath = process.argv[2]
const db = new DatabaseSync(dbPath, { readOnly: true })
const rows = db
  .prepare("SELECT type, name, sql FROM sqlite_master WHERE type IN ('table','index') ORDER BY type, name")
  .all()
for (const r of rows) console.log(`${r.type} ${r.name}: ${r.sql}`)
try {
  const c = db.prepare('SELECT COUNT(*) AS n FROM accounts').get()
  console.log('ACCOUNT_COUNT=' + c.n)
} catch (e) {
  console.log('accounts table err: ' + e.message)
}
db.close()
