#!/usr/bin/env node
/**
 * verify-update-signature.mjs
 *
 * Independent, offline verification that built updater artifacts (installers +
 * their `.sig` sidecars) genuinely verify against the PUBLIC key embedded in
 * `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`). Run by
 * .github/workflows/release.yml AFTER downloading artifacts and BEFORE the
 * public release / manifest are produced, so a mis-signed or wrong-platform
 * build can never be published.
 *
 * It uses ONLY the production PUBLIC key — never a private key — so it is safe
 * to run in CI. This is deliberately separate from the Rust `updater_signature`
 * integration test, which uses a dedicated throwaway TEST key so that `cargo
 * test` in normal CI needs no production material.
 *
 * Signature scheme mirrors tauri-plugin-updater: minisign Ed25519, non-prehashed,
 * over the raw file bytes. The `.sig` sidecar is the base64 of the minisign text
 * block (same form the updater manifest `signature` field carries).
 *
 * Usage:
 *   node scripts/verify-update-signature.mjs --dir <artifactsDir> \
 *     --require windows-x86_64[,darwin-aarch64,...] [--config <tauri.conf.json>]
 *
 * Exit 0 only if every required platform has at least one artifact whose
 * signature verifies against the embedded key, and no *verified* artifact maps to
 * an unexpected platform. Any failure exits non-zero (blocking publication).
 */

import { readFileSync, readdirSync, existsSync } from 'fs'
import { join, resolve, dirname, sep, basename } from 'path'
import { fileURLToPath } from 'url'
import { createPublicKey, createHash, verify } from 'crypto'

// Ed25519 SPKI DER prefix; append the raw 32-byte public key to build a SubjectPublicKeyInfo.
const SPKI_ED25519_PREFIX = Buffer.from('302a300506032b6570032100', 'hex')

function parseArgs(argv) {
  const out = { config: 'src-tauri/tauri.conf.json', require: [] }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--dir') out.dir = argv[++i]
    else if (a === '--config') out.config = argv[++i]
    else if (a === '--require') out.require = argv[++i].split(',').map((s) => s.trim()).filter(Boolean)
    else if (a === '--help' || a === '-h') out.help = true
  }
  return out
}

function embeddedPubkeyB64(configPath) {
  const json = JSON.parse(readFileSync(configPath, 'utf-8'))
  const pk = json?.plugins?.updater?.pubkey
  if (typeof pk !== 'string' || !pk.trim()) {
    throw new Error(`plugins.updater.pubkey missing/empty in ${configPath}`)
  }
  return pk.trim()
}

function decodeMinisignPubkey(b64) {
  const text = Buffer.from(b64, 'base64').toString('utf-8')
  const lines = text.split(/\r?\n/).filter((l) => l.length)
  if (lines.length < 2) throw new Error('pubkey block has too few lines')
  const body = Buffer.from(lines[1].trim(), 'base64')
  if (body.length !== 42) throw new Error(`unexpected minisign pubkey body length ${body.length}`)
  return { keyid: body.subarray(2, 10), pub: body.subarray(10, 42) }
}

function decodeMinisignSig(b64) {
  const text = Buffer.from(b64, 'base64').toString('utf-8')
  const lines = text.split(/\r?\n/).filter((l) => l.length)
  if (lines.length < 2) throw new Error('signature block has too few lines')
  const body = Buffer.from(lines[1].trim(), 'base64')
  if (body.length !== 74) throw new Error(`unexpected minisign signature body length ${body.length}`)
  return { alg: body.subarray(0, 2).toString('latin1'), keyid: body.subarray(2, 10), sig: body.subarray(10, 74) }
}

// tauri's updater key is the password-less minisign Ed25519 key. Mirror
// `minisign-verify` with allow_legacy = true (exactly what tauri-plugin-updater
// does): algorithm "ED" signs BLAKE2b-512(file) — the current format — while the
// legacy "Ed" algorithm signs the raw file bytes. Any other algorithm is refused.
function signatureValid(pubKeyRaw, sig, data) {
  const publicKey = createPublicKey({
    key: Buffer.concat([SPKI_ED25519_PREFIX, pubKeyRaw]),
    format: 'der',
    type: 'spki',
  })
  if (sig.alg === 'ED') {
    const digest = createHash('blake2b512').update(data).digest()
    return verify(null, digest, publicKey, sig.sig)
  }
  if (sig.alg === 'Ed') {
    return verify(null, data, publicKey, sig.sig)
  }
  throw new Error(`unsupported minisign signature algorithm ${JSON.stringify(sig.alg)}`)
}

function walk(dir) {
  const out = []
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name)
    if (e.isDirectory()) out.push(...walk(p))
    else out.push(p)
  }
  return out
}

// Map an artifact filename to its updater platform key(s), mirroring
// gen-updater-manifest.mjs exactly, so the gate and the manifest agree.
function platformsFor(name) {
  if (name.endsWith('.sig')) return []
  if (name.endsWith('-setup.exe')) return ['windows-x86_64']
  if (name.endsWith('.app.tar.gz')) return ['darwin-aarch64', 'darwin-x86_64']
  if (name.endsWith('.AppImage')) return ['linux-x86_64']
  return [] // msi / deb are plain download assets, not updater payloads
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  if (args.help || !args.dir) {
    console.error('Usage: verify-update-signature.mjs --dir <artifactsDir> --require <platforms[,]> [--config <path>]')
    process.exit(2)
  }
  const artifactsDir = resolve(args.dir)
  const scriptDir = dirname(fileURLToPath(import.meta.url))
  const configPath = resolve(scriptDir, '..', args.config)

  const pub = decodeMinisignPubkey(embeddedPubkeyB64(configPath))
  console.log(`Embedded updater public key id: ${pub.keyid.toString('hex')}`)

  if (!args.require.length) {
    console.error('✗ --require must list at least one expected platform key.')
    process.exit(1)
  }

  const files = walk(artifactsDir).filter((f) => platformsFor(basename(f)).length)
  if (!files.length) {
    console.error(`✗ No updater artifacts found under ${artifactsDir}`)
    process.exit(1)
  }

  const verifiedByPlatform = {}
  let failures = 0

  for (const file of files) {
    const sigPath = file + '.sig'
    if (!existsSync(sigPath)) {
      console.error(`  ✗ ${basename(file)}: missing ${basename(sigPath)}`)
      failures++
      continue
    }
    const sigB64 = readFileSync(sigPath, 'utf-8').trim()
    let sig
    try {
      sig = decodeMinisignSig(sigB64)
    } catch (e) {
      console.error(`  ✗ ${basename(file)}: cannot decode signature (${e.message})`)
      failures++
      continue
    }
    if (!sig.keyid.equals(pub.keyid)) {
      console.error(
        `  ✗ ${basename(file)}: signature keyid ${sig.keyid.toString('hex')} does not match embedded key ${pub.keyid.toString('hex')}`
      )
      failures++
      continue
    }
    const data = readFileSync(file)
    let ok = false
    try {
      ok = signatureValid(pub.pub, sig, data)
    } catch (e) {
      console.error(`  ✗ ${basename(file)}: verify error (${e.message})`)
      failures++
      continue
    }
    if (!ok) {
      console.error(`  ✗ ${basename(file)}: SIGNATURE DOES NOT VERIFY against the embedded production public key`)
      failures++
      continue
    }
    const keys = platformsFor(basename(file))
    for (const k of keys) (verifiedByPlatform[k] ||= []).push(basename(file))
    console.log(`  ✓ ${basename(file)} verified (${keys.join(', ')})`)
  }

  // Exactly-intended-platform checks.
  const required = new Set(args.require)
  const present = new Set(Object.keys(verifiedByPlatform))

  const missing = [...required].filter((k) => !present.has(k))
  const unexpected = [...present].filter((k) => !required.has(k))

  for (const k of missing) {
    console.error(`✗ required platform artifact missing/unverified: ${k}`)
    failures++
  }
  for (const k of unexpected) {
    console.error(`✗ verified artifact for UNEXPECTED platform (not in --require): ${k}`)
    failures++
  }

  if (failures) {
    console.error(`\n✗ Verification FAILED with ${failures} problem(s); refusing to publish.`)
    process.exit(1)
  }
  console.log(`\n✓ All required artifacts verify against the embedded production key: ${[...required].sort().join(', ')}`)
}

main()
