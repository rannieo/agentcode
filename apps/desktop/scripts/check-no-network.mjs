// Trust rule: the app makes no network calls. Static guard run by `pnpm check`:
// - the webview CSP allows no remote sources,
// - the frontend has no request APIs or remote URLs,
// - our Rust code opens no TCP/UDP sockets and uses no HTTP client.
// Tauri itself links an HTTP client, so dependencies aren't checked; the runtime test
// (scripts/acceptance.sh net) covers what this can't.
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

const root = new URL('../../..', import.meta.url).pathname
const failures = []

const csp = JSON.parse(readFileSync(join(root, 'apps/desktop/src-tauri/tauri.conf.json'), 'utf8')).app.security.csp
const allowed = new Set(["'self'", "'unsafe-inline'", 'ipc:', 'http://ipc.localhost', 'data:'])
for (const directive of csp.split(';')) {
  const [name, ...sources] = directive.trim().split(/\s+/)
  for (const src of sources) if (!allowed.has(src)) failures.push(`CSP ${name} allows ${src}`)
}

function* files(dir, exts) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name)
    if (e.isDirectory()) yield* files(p, exts)
    else if (exts.some((x) => e.name.endsWith(x)) && !e.name.endsWith('.test.ts')) yield p
  }
}

function scan(dirs, exts, pattern, what) {
  for (const dir of dirs)
    for (const f of files(join(root, dir), exts))
      readFileSync(f, 'utf8')
        .split('\n')
        .forEach((line, i) => {
          const m = line.match(pattern)
          if (m) failures.push(`${f.slice(root.length)}:${i + 1}: ${what} (${m[0]})`)
        })
}

scan(
  ['apps/desktop/src'],
  ['.ts', '.vue'],
  /\bfetch\s*\(|XMLHttpRequest|WebSocket|EventSource|sendBeacon|https?:\/\//,
  'network API or remote URL in the frontend',
)
scan(['apps/desktop'], ['index.html'], /https?:\/\//, 'remote URL in index.html')
scan(
  ['crates', 'apps/desktop/src-tauri/src'],
  ['.rs'],
  /\b(TcpStream|TcpListener|UdpSocket|ToSocketAddrs|reqwest|hyper|ureq)\b/,
  'network code in Rust',
)

if (failures.length) {
  console.error(`No-network check failed:\n  ${failures.join('\n  ')}`)
  process.exit(1)
}
console.log('no-network: ok')
