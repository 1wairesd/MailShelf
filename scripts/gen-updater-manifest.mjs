#!/usr/bin/env node
/**
 * Generate a Tauri updater manifest (latest.json / beta.json) from built
 * installer artifacts produced by .github/workflows/release.yml.
 *
 * Usage:
 *   node scripts/gen-updater-manifest.mjs <artifactsDir> <outFile> <owner/repo> <tag>
 *
 * <artifactsDir> is the directory where `actions/download-artifact` placed the
 * per-platform bundles. Only installers that have a sibling `<file>.sig`
 * (created by `tauri build` with createUpdaterArtifacts + a signing key) are
 * included — an unsigned installer can never enter an update manifest.
 *
 * Platform keys understood by tauri-plugin-updater:
 *   windows-x86_64  → nsis .exe
 *   darwin-aarch64  → universal .app.tar.gz
 *   darwin-x86_64   → universal .app.tar.gz
 *   linux-x86_64    → .AppImage
 */

import { readdirSync, readFileSync, existsSync, writeFileSync } from 'fs'
import { join, resolve, dirname, sep } from 'path'
import { fileURLToPath } from 'url'

const [artifactsDir, outFile, repo, tag] = process.argv.slice(2)
if (!artifactsDir || !outFile || !repo || !tag) {
  console.error('Usage: gen-updater-manifest.mjs <artifactsDir> <outFile> <owner/repo> <tag>')
  process.exit(1)
}

const __dirname = dirname(fileURLToPath(import.meta.url))
const version = JSON.parse(readFileSync(resolve(__dirname, '../package.json'), 'utf-8')).version

function walk(dir) {
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walk(p))
    else out.push(p)
  }
  return out
}

const base = `https://github.com/${repo}/releases/download/${tag}/`
const fileName = (p) => p.split(sep).pop()
const sigOf = (p) => (existsSync(p + '.sig') ? readFileSync(p + '.sig', 'utf-8').trim() : null)

const platforms = {}
function add(key, file) {
  const signature = sigOf(file)
  if (!signature) {
    console.warn(`  ! skipping ${fileName(file)} for ${key}: no .sig next to it`)
    return
  }
  platforms[key] = { signature, url: base + encodeURIComponent(fileName(file)) }
  console.log(`  + ${key}: ${fileName(file)}`)
}

for (const file of walk(artifactsDir)) {
  const n = fileName(file)
  if (n.endsWith('.sig')) continue
  // Windows: NSIS setup only (MSI is a plain download asset, not an update payload).
  if (n.endsWith('-setup.exe')) add('windows-x86_64', file)
  // macOS: the universal .app.tar.gz covers both Apple Silicon and Intel.
  else if (n.endsWith('.app.tar.gz')) { add('darwin-aarch64', file); add('darwin-x86_64', file) }
  // Linux: AppImage (deb is a plain download asset).
  else if (n.endsWith('.AppImage')) add('linux-x86_64', file)
}

const keys = Object.keys(platforms)
if (keys.length === 0) {
  console.error('  ✗ No signed updater artifacts found — nothing to put in the manifest.')
  console.error('    (Build must run with TAURI_SIGNING_PRIVATE_KEY set; see docs/SIGNING.md)')
  process.exit(1)
}

const manifest = {
  version,
  notes: `https://github.com/${repo}/releases/tag/${tag}`,
  pub_date: new Date().toISOString(),
  platforms,
}

writeFileSync(outFile, JSON.stringify(manifest, null, 2) + '\n', 'utf-8')
console.log(`  ✓ Wrote ${outFile} (version ${version}, platforms: ${keys.join(', ')})`)
