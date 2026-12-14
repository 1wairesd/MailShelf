#!/usr/bin/env node
/**
 * Deterministic synthetic dataset generator for the Electron-vs-Tauri
 * benchmarks (docs/migration.md §13, scripts/bench/*).
 *
 *   node scripts/bench/gen-synth.mjs [outFile] [count]
 *
 * Same seed → byte-identical file, so both apps import exactly the same data.
 * Shape matches the JSON import format ({version:1, accounts:[...]}) used by
 * both implementations.
 */

import { mkdirSync, writeFileSync } from 'fs'
import { dirname, resolve } from 'path'

const out = resolve(process.argv[2] ?? '.verify/bench/synth-accounts.json')
const count = Number(process.argv[3] ?? 10_000)

function mulberry32(seed) {
  let a = seed >>> 0
  return () => {
    a = (a + 0x6d2b79f5) >>> 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

const rand = mulberry32(20261214)
const pick = (arr) => arr[Math.floor(rand() * arr.length)]

const domains = ['gmail.com', 'outlook.com', 'yahoo.com', 'proton.me', 'fastmail.com', 'hey.com', 'zoho.com', 'mail.com']
const statuses = ['active', 'exhausted', 'waiting-reset', 'dead', 'archived']
const words = ['invoice', 'refund', 'newsletter', 'otp', 'marketing', 'support', 'billing', 'trial', 'invite', 'receipt', 'alert', 'digest']
const names = ['alex', 'sam', 'jordan', 'taylor', 'casey', 'river', 'quinn', 'morgan', 'kai', 'noel', 'iris', 'ivan', 'maya', 'leo', 'nina']
const tagPool = Array.from({ length: 40 }, (_, i) => `tag${String(i).padStart(2, '0')}`)
const pwChars = 'abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789!@#$%^&*'

function password() {
  let s = ''
  for (let i = 0; i < 16; i++) s += pwChars[Math.floor(rand() * pwChars.length)]
  return s
}

const accounts = []
for (let i = 0; i < count; i++) {
  const n = String(i + 1).padStart(5, '0')
  const firstName = pick(names)
  const lastName = pick(names)
  const tags = []
  const tagCount = Math.floor(rand() * 4) // 0..3
  while (tags.length < tagCount) {
    const t = pick(tagPool)
    if (!tags.includes(t)) tags.push(t)
  }
  accounts.push({
    email: `${firstName}.${lastName}${n}@${pick(domains)}`,
    password: password(),
    provider: pick(['generic', 'gmail', 'outlook', 'yahoo', 'custom']),
    notes: `${pick(words)} ${pick(words)} #${n} contact ${firstName} ${lastName} mailbox ${i % 977}`,
    tags,
    status: pick(statuses),
  })
}

const doc = { version: 1, accounts }
mkdirSync(dirname(out), { recursive: true })
writeFileSync(out, JSON.stringify(doc, null, 2), 'utf-8')
console.log(`✓ ${out}: ${count} accounts`)
