#!/usr/bin/env node
/**
 * MailShelf startup pipeline profiler (over CDP, no app rebuild).
 *
 * Captures, all relative to an absolute launch epoch (--t0):
 *   target_ms      – first CDP "page" target exists (WebView2/Chromium ready,
 *                    renderer process + document created)
 *   fcp_ms         – first-contentful-paint  (first meaningful render)
 *   dom_ms         – document.readyState === 'complete' (load event; waits on
 *                    render-blocking subresources such as external stylesheets)
 *   interactive_ms – app usable: shell mounted AND initial load resolved
 *                    (virtualized rows for N>0, or the empty-state for N===0,
 *                    and the list loading spinner gone)
 *
 * It also dumps the browser resource-timing and navigation-timing entries so the
 * bottleneck (external font fetch vs data render) can be attributed by
 * measurement, not assumption.
 *
 * Usage:
 *   node scripts/bench/startup-profile.mjs --port 9333 --t0 <epochMs> [--timeout 60000]
 * Prints one JSON object to stdout.
 */

const args = process.argv.slice(2)
const get = (n, d) => { const i = args.indexOf(`--${n}`); return i >= 0 && args[i + 1] !== undefined ? args[i + 1] : d }
const port = parseInt(get('port', '9333'), 10)
const t0 = parseInt(get('t0', String(Date.now())), 10)
const timeout = parseInt(get('timeout', '60000'), 10)
const base = `http://127.0.0.1:${port}`
const rel = () => Date.now() - t0
const deadline = Date.now() + timeout
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const INTERACTIVE_EXPR =
  "(function(){" +
  "var root=document.getElementById('root');" +
  "var shell=root&&root.childElementCount>0;" +
  "var spinner=!!document.querySelector('.animate-spin');" +
  "var rows=document.querySelectorAll('[data-index]').length;" +
  "var empty=document.body&&document.body.innerText.indexOf('No accounts found')>=0;" +
  "return JSON.stringify({rs:document.readyState,shell:shell,spinner:spinner,rows:rows,empty:empty});})()"

const DUMP_EXPR =
  "(function(){" +
  "var paints=performance.getEntriesByType('paint').map(function(p){return {name:p.name,startTime:p.startTime};});" +
  "var nav=performance.getEntriesByType('navigation')[0]||{};" +
  "var res=performance.getEntriesByType('resource').map(function(r){return {name:r.name,startTime:Math.round(r.startTime),duration:Math.round(r.duration),responseEnd:Math.round(r.responseEnd),transferSize:r.transferSize};});" +
  "return JSON.stringify({timeOrigin:performance.timeOrigin,origin:location.href,nav:{fetchStart:Math.round(nav.fetchStart||0),requestStart:Math.round(nav.requestStart||0),responseStart:Math.round(nav.responseStart||0),responseEnd:Math.round(nav.responseEnd||0),domContentLoaded:Math.round(nav.domContentLoadedEventEnd||0),load:Math.round(nav.loadEventEnd||0),duration:Math.round(nav.duration||0)},paints:paints,resources:res});})()"

async function findTarget() {
  try {
    const r = await fetch(`${base}/json/list`, { signal: AbortSignal.timeout(2000) })
    if (!r.ok) return null
    const list = await r.json()
    const pages = list.filter((t) => t.type === 'page' && t.webSocketDebuggerUrl)
    return pages.find((t) => (t.title || '').includes('MailShelf')) || pages[0] || null
  } catch { return null }
}

function cdpEval(ws, expr, id) {
  return new Promise((resolve, reject) => {
    const onMsg = (ev) => {
      let m; try { m = JSON.parse(typeof ev === 'string' ? ev : ev.data) } catch { return }
      if (m.id === id) { ws.removeEventListener('message', onMsg); m.error ? reject(new Error(m.error.message)) : resolve(m.result) }
    }
    ws.addEventListener('message', onMsg)
    ws.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression: expr, returnByValue: true } }))
    setTimeout(() => { ws.removeEventListener('message', onMsg); reject(new Error('cdp timeout')) }, 5000)
  })
}

async function evalJson(ws, expr, idRef) {
  const r = await cdpEval(ws, expr, idRef.id++)
  return r && r.result && r.result.value ? JSON.parse(r.result.value) : null
}

async function main() {
  let target = null, target_ms = null
  while (Date.now() < deadline) { target = await findTarget(); if (target) { target_ms = rel(); break } await sleep(15) }
  if (!target) { process.stdout.write(JSON.stringify({ ok: false, stage: 'no-target', target_ms }) + '\n'); process.exit(2) }

  const ws = new WebSocket(target.webSocketDebuggerUrl)
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('ws error')) })

  const idRef = { id: 1 }
  let fcp_ms = null, dom_ms = null, interactive_ms = null

  while (Date.now() < deadline) {
    let st = null
    try { st = await evalJson(ws, INTERACTIVE_EXPR, idRef) } catch { /* navigating */ }
    if (st) {
      if (dom_ms === null && st.rs === 'complete') dom_ms = rel()
      const done = st.rs === 'complete' && st.shell && !st.spinner && (st.rows > 0 || st.empty)
      if (done && interactive_ms === null) { interactive_ms = rel(); break }
    }
    await sleep(15)
  }

  // Dump browser-side timings (FCP computed against t0 via timeOrigin).
  let dump = null
  try { dump = await evalJson(ws, DUMP_EXPR, idRef) } catch { }
  try { ws.close() } catch { }

  let fcp_abs = null
  if (dump && Array.isArray(dump.paints)) {
    const f = dump.paints.find((p) => p.name === 'first-contentful-paint') || dump.paints.find((p) => p.name === 'first-paint')
    if (f) fcp_abs = dump.timeOrigin + f.startTime
  }
  if (fcp_abs) fcp_ms = Math.round(fcp_abs - t0)

  const ok = interactive_ms !== null
  process.stdout.write(JSON.stringify({
    ok, stage: ok ? 'interactive' : 'timeout',
    target_ms, fcp_ms, dom_ms, interactive_ms,
    timeorigin_launch_ms: dump ? Math.round(dump.timeOrigin - t0) : null,
    domcontentloaded_ms: dump ? Math.round(dump.timeOrigin + dump.nav.domContentLoaded - t0) : null,
    load_event_ms: dump ? Math.round(dump.timeOrigin + dump.nav.load - t0) : null,
    nav: dump ? {
      fetch_start_ms: dump.timeOrigin + dump.nav.fetchStart - t0,
      request_start_ms: dump.timeOrigin + dump.nav.requestStart - t0,
      response_start_ms: dump.timeOrigin + dump.nav.responseStart - t0,
      response_end_ms: dump.timeOrigin + dump.nav.responseEnd - t0,
      doc_duration_ms: dump.nav.duration,
    } : null,
    origin: dump ? dump.origin : null,
    resources: dump ? dump.resources : [],
  }) + '\n')
  process.exit(ok ? 0 : 2)
}

main().catch((e) => {
  process.stdout.write(JSON.stringify({ ok: false, stage: 'error', error: String(e && e.message || e) }) + '\n')
  process.exit(1)
})
