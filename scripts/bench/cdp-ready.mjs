#!/usr/bin/env node
/**
 * MailShelf §2 startup helper — measures "full UI readiness to interact" over the
 * Chrome DevTools Protocol, which BOTH shipped binaries expose without a rebuild:
 *   * Electron   → --remote-debugging-port=<port>
 *   * WebView2   → WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>
 *
 * "Window shown" is measured separately by the PowerShell wrapper (native
 * MainWindowHandle); this script only reports the renderer milestones, all as
 * milliseconds relative to an absolute launch epoch passed via --t0:
 *   target_ms  – first CDP "page" target appeared (webview created)
 *   dom_ms     – document.readyState === 'complete'
 *   ui_ms      – app is interactable: shell + first virtualized account rows
 *                rendered ([data-index] present). The virtual list only renders
 *                rows once loadAccounts() resolves, so this is the true
 *                "ready to interact" point, not merely DOM-complete.
 *
 * Usage:
 *   node scripts/bench/cdp-ready.mjs --port 9333 --t0 <epochMs> [--timeout 45000]
 * Prints a single JSON line to stdout. Exits 0 on ui-ready, 2 on timeout, 1 on error.
 */

const args = process.argv.slice(2)
const get = (name, def) => {
  const i = args.indexOf(`--${name}`)
  return i >= 0 && args[i + 1] !== undefined ? args[i + 1] : def
}
const port = parseInt(get('port', '9333'), 10)
const t0 = parseInt(get('t0', String(Date.now())), 10)
const timeout = parseInt(get('timeout', '45000'), 10)
const base = `http://127.0.0.1:${port}`

const rel = () => Date.now() - t0
const deadline = Date.now() + timeout
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const READY_EXPR =
  "JSON.stringify({rs:document.readyState," +
  "rows:document.querySelectorAll('[data-index]').length," +
  "root:(document.getElementById('root')||{}).childElementCount||0})"

async function findPageTarget() {
  try {
    const res = await fetch(`${base}/json/list`, { signal: AbortSignal.timeout(2000) })
    if (!res.ok) return null
    const list = await res.json()
    // Prefer the MailShelf app page over devtools/blank targets.
    const pages = list.filter((t) => t.type === 'page' && t.webSocketDebuggerUrl)
    const app =
      pages.find((t) => (t.title || '').includes('MailShelf')) ||
      pages.find((t) => (t.url || '').includes('index') || (t.url || '').startsWith('http://localhost') || (t.url || '').startsWith('tauri://')) ||
      pages[0]
    return app || null
  } catch {
    return null
  }
}

// Minimal CDP client over a single WebSocket: evaluate an expression, read one reply.
function cdpEval(ws, expr, id) {
  return new Promise((resolve, reject) => {
    const onMessage = (ev) => {
      let msg
      try { msg = JSON.parse(typeof ev === 'string' ? ev : ev.data) } catch { return }
      if (msg.id === id) {
        ws.removeEventListener('message', onMessage)
        if (msg.error) reject(new Error(msg.error.message || 'cdp error'))
        else resolve(msg.result)
      }
    }
    ws.addEventListener('message', onMessage)
    ws.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression: expr, returnByValue: true } }))
    setTimeout(() => { ws.removeEventListener('message', onMessage); reject(new Error('cdp timeout')) }, 4000)
  })
}

async function main() {
  // 1. Wait for a page target (the webview window exists).
  let target = null
  let target_ms = null
  while (Date.now() < deadline) {
    target = await findPageTarget()
    if (target) { target_ms = rel(); break }
    await sleep(15)
  }
  if (!target) {
    process.stdout.write(JSON.stringify({ ok: false, stage: 'no-target', target_ms: null, dom_ms: null, ui_ms: null }) + '\n')
    process.exit(2)
  }

  // 2. Connect and poll readiness milestones.
  const ws = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('ws error')) })

  let dom_ms = null, ui_ms = null, msgId = 0
  while (Date.now() < deadline) {
    let parsed = null
    try {
      const r = await cdpEval(ws, READY_EXPR, ++msgId)
      parsed = r && r.result && r.result.value ? JSON.parse(r.result.value) : null
    } catch { /* page may still be navigating; keep polling */ }
    if (parsed) {
      if (dom_ms === null && parsed.rs === 'complete') dom_ms = rel()
      if (parsed.rs === 'complete' && parsed.rows > 0) { ui_ms = rel(); break }
    }
    await sleep(15)
  }
  try { ws.close() } catch { /* ignore */ }

  const ok = ui_ms !== null
  process.stdout.write(JSON.stringify({ ok, stage: ok ? 'ui-ready' : 'timeout', target_ms, dom_ms, ui_ms }) + '\n')
  process.exit(ok ? 0 : 2)
}

main().catch((e) => {
  process.stdout.write(JSON.stringify({ ok: false, stage: 'error', error: String(e && e.message || e) }) + '\n')
  process.exit(1)
})
