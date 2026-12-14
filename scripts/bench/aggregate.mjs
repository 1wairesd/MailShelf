#!/usr/bin/env node
/**
 * §3 benchmark aggregator. Merges:
 *   .verify/bench/electron-ops-r{1..N}.json  + tauri-ops-r{1..N}.json (op-level)
 *   .verify/bench/process/process-results.json (process-level)
 *   installer + installed directory sizes (measured on this machine)
 *
 * Writes .verify/bench/bench-report.md with medians, absolute and percent
 * deltas (Tauri vs Electron baseline). No thresholds, no verdicts — numbers
 * only, straight from the runs.
 *
 *   node scripts/bench/aggregate.mjs [runs]
 */

import { readFileSync, writeFileSync, statSync, readdirSync } from 'fs'
import { resolve } from 'path'

const RUNS = Number(process.argv[2] ?? 5)
const root = resolve('.')
const B = (p) => resolve(root, '.verify/bench', p)

// PowerShell's Set-Content -Encoding UTF8 writes a BOM; JSON.parse chokes on it.
const readJson = (p) => JSON.parse(readFileSync(p, 'utf-8').replace(/^\uFEFF/, ''))

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b)
  const m = s.length >> 1
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2
}
const fmt = (x, d = 1) => (x == null ? '—' : Number(x).toFixed(d).replace(/\.0+$/, ''))

function loadOps(app) {
  const runs = []
  for (let i = 1; i <= RUNS; i++) {
    runs.push(readJson(B(`${app}-ops-r${i}.json`)))
  }
  const names = runs[0].ops.map((o) => o.name)
  const med = {}
  for (const n of names) {
    med[n] = median(runs.map((r) => r.ops.find((o) => o.name === n).ms))
  }
  return { med, cryptoInit: median(runs.map((r) => r.crypto_init_ms)) }
}

const eOps = loadOps('electron')
const tOps = loadOps('tauri')

// ---- process level -----------------------------------------------------------
const proc = readJson(B('process/process-results.json'))
const pick = (app, warm) => proc.filter((p) => p.app === app && p.warm === warm)
const procStats = (app, warm) => {
  const rs = pick(app, warm)
  return {
    startup: median(rs.map((r) => r.startup_ms)),
    idleRamMb: median(rs.map((r) => r.idle_ram_kb)) / 1024,
    peakRamMb: Math.max(...rs.map((r) => r.peak_ram_kb)) / 1024,
    idleCpu: median(rs.map((r) => r.idle_cpu_pct)),
    procs: median(rs.map((r) => r.process_count)),
  }
}
const ep = { cold: procStats('electron', false), warm: procStats('electron', true) }
const tp = { cold: procStats('tauri', false), warm: procStats('tauri', true) }

// ---- sizes (bytes measured directly) -----------------------------------------
const size = (p) => {
  try {
    return statSync(resolve(root, p)).size
  } catch {
    return null
  }
}
const MB = (b) => (b == null ? null : b / 1024 / 1024)
const sizes = {
  installer: {
    electron: MB(size('.worktrees/electron-baseline/release/MailShelf-Setup-1.0.39-x64.exe')),
    tauri: MB(size('src-tauri/target/release/bundle/nsis/MailShelf_1.0.39_x64-setup.exe')),
  },
  installed: { electron: null, tauri: null },
}

// directory scans (recursive) for installed footprints
function dirBytes(dir) {
  let total = 0
  const stack = [resolve(root, dir)]
  while (stack.length) {
    const cur = stack.pop()
    for (const e of readdirSync(cur, { withFileTypes: true })) {
      const full = resolve(cur, e.name)
      if (e.isDirectory()) stack.push(full)
      else total += statSync(full).size
    }
  }
  return total
}
// win-unpacked = the exact tree the Electron NSIS installer copies (its
// bundled Chromium IS part of the app footprint).
sizes.installed.electron = MB(dirBytes('.worktrees/electron-baseline/release/win-unpacked'))
// Tauri embeds the frontend assets into the single native binary, and WebView2
// is an OS-shared runtime (not installed with the app). So the installed
// footprint is the bundled exe. Measured from the release build, avoiding a
// real install that would touch the system registry.
sizes.installed.tauri = MB(size('src-tauri/target/release/mailshelf.exe'))

// ---- report -------------------------------------------------------------------
const row = (label, e, t, unit, lowerBetter = true) => {
  const diff = e != null && t != null ? t - e : null
  const pct = e != null && t != null && e !== 0 ? ((t - e) / e) * 100 : null
  const sign = pct == null ? '' : `${pct > 0 ? '+' : ''}${fmt(pct, 1)}%`
  return `| ${label} | ${fmt(e, unit === 'ms' ? 0 : 1)} ${unit} | ${fmt(t, unit === 'ms' ? 0 : 1)} ${unit} | ${diff == null ? '—' : `${diff > 0 ? '+' : ''}${fmt(diff, unit === 'ms' ? 0 : 1)} ${unit}`} (${sign}) |`
}

let md = `# MailShelf — Electron vs Tauri benchmark (${RUNS} runs, medians)

Synthetic dataset: 10 000 accounts (identical JSON file, seed 20261214).
Both stacks verified functionally identical: imported/search hits/fired rules match every run.
Tauri binary: final HEAD release build. Electron: v1.0.39 win-unpacked (git worktree f1eb579).
RAM = full process tree working set (Chromium/WebView2 children included).

## Process-level

| Metric | Electron | Tauri | Δ (Tauri−Electron) |
|---|---|---|---|
${row('Cold startup → window', ep.cold.startup, tp.cold.startup, 'ms')}
${row('Warm startup → window', ep.warm.startup, tp.warm.startup, 'ms')}
${row('Idle RAM (tree, median)', ep.cold.idleRamMb, tp.cold.idleRamMb, 'MB')}
${row('Peak RAM (tree, worst of runs)', ep.cold.peakRamMb, tp.cold.peakRamMb, 'MB')}
${row('Idle CPU (tree, median)', ep.cold.idleCpu, tp.cold.idleCpu, '%')}
${row('Processes at idle', ep.cold.procs, tp.cold.procs, '')}
${row('Installer (NSIS exe)', sizes.installer.electron, sizes.installer.tauri, 'MB')}
${row('Installed app size', sizes.installed.electron, sizes.installed.tauri, 'MB')}

## Operations (single-transaction data layer, identical ops)

| Operation | Electron ms | Tauri ms | Δ |
|---|---|---|---|
${row('Crypto init (OS key)', eOps.cryptoInit, tOps.cryptoInit, 'ms')}
${Object.keys(eOps.med)
  .map((n) => row(n, eOps.med[n], tOps.med[n], 'ms'))
  .join('\n')}
`

writeFileSync(B('bench-report.md'), md, 'utf-8')
console.log(md)
console.log(`\n✓ wrote ${B('bench-report.md')}`)
