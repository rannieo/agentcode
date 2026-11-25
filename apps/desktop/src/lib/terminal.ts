import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import { Channel } from '@tauri-apps/api/core'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { commands, type Agent } from '../bindings.ts'
import { xtermHandlesKey } from './keys.ts'

export interface TermHandle {
  focus(): void
  dispose(): void
}

const theme = {
  background: '#111214',
  foreground: '#d4d4d8',
  cursor: '#d4d4d8',
  cursorAccent: '#111214',
  selectionBackground: '#3f3f46',
  black: '#18181b', brightBlack: '#52525b',
  red: '#f87171', brightRed: '#fca5a5',
  green: '#4ade80', brightGreen: '#86efac',
  yellow: '#facc15', brightYellow: '#fde047',
  blue: '#60a5fa', brightBlue: '#93c5fd',
  magenta: '#c084fc', brightMagenta: '#d8b4fe',
  cyan: '#22d3ee', brightCyan: '#67e8f9',
  white: '#d4d4d8', brightWhite: '#fafafa',
}

const shellQuote = (p: string) => `'${p.replaceAll("'", `'\\''`)}'`

/**
 * Mounts xterm in `el` and connects it to a fresh PTY. The byte path is
 * Channel.onmessage -> per-frame batch -> term.write(); nothing here is reactive.
 */
export async function mountTerminal(
  el: HTMLElement,
  opts: { agent: Agent; optionAsMeta: boolean },
): Promise<TermHandle> {
  const term = new Terminal({
    cursorBlink: false, // perf rule 1: a blinking cursor repaints forever
    macOptionIsMeta: opts.optionAsMeta,
    macOptionClickForcesSelection: true,
    fontFamily: 'Menlo, ui-monospace, monospace', // Note: system font until bundled fonts land (step 8)
    fontSize: 13,
    lineHeight: 1.2,
    scrollback: 10_000,
    theme,
  })
  const fit = new FitAddon()
  term.loadAddon(fit)
  term.open(el)
  try {
    const webgl = new WebglAddon()
    webgl.onContextLoss(() => webgl.dispose()) // falls back to the DOM renderer
    term.loadAddon(webgl)
  } catch {
    // WebGL unavailable: DOM renderer is fine.
  }
  term.attachCustomKeyEventHandler(xtermHandlesKey)
  fit.fit()

  // Perf rule 3: coalesce chunks that arrive within one frame into a single write.
  let pending: Uint8Array[] = []
  let frame = 0
  const flush = () => {
    frame = 0
    const chunks = pending
    pending = []
    if (chunks.length === 1) return term.write(chunks[0])
    const out = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0))
    let off = 0
    for (const c of chunks) {
      out.set(c, off)
      off += c.length
    }
    term.write(out)
  }
  // ResizeObserver is event-driven; refit at most once per frame.
  let fitFrame = 0
  const ro = new ResizeObserver(() => {
    if (!fitFrame) fitFrame = requestAnimationFrame(() => ((fitFrame = 0), fit.fit()))
  })
  ro.observe(el)

  const onData = new Channel<ArrayBuffer>()
  onData.onmessage = (buf) => {
    pending.push(new Uint8Array(buf))
    if (!frame) frame = requestAnimationFrame(flush)
  }
  const onExit = new Channel<number>()
  onExit.onmessage = (code) => term.write(`\r\n\x1b[2m[process exited: ${code}]\x1b[0m\r\n`)

  let id: number
  try {
    id = await commands.ptySpawn(opts.agent, term.cols, term.rows, onData, onExit)
  } catch (e) {
    term.write(`\x1b[31mcould not start ${opts.agent}: ${String(e)}\x1b[0m\r\n`)
    return {
      focus: () => term.focus(),
      dispose() {
        ro.disconnect()
        if (fitFrame) cancelAnimationFrame(fitFrame)
        term.dispose()
      },
    }
  }

  const subs = [
    term.onData((d) => void commands.ptyWrite(id, d)),
    term.onBinary((d) => void commands.ptyWriteBinary(id, Array.from(d, (c) => c.charCodeAt(0) & 0xff))),
    term.onResize(({ cols, rows }) => void commands.ptyResize(id, cols, rows)),
  ]

  // Note: window-wide drop target; hit-test by position once there are splits (step 3).
  const unlistenDrop = await getCurrentWebview().onDragDropEvent((e) => {
    if (e.payload.type === 'drop' && e.payload.paths.length) {
      term.paste(e.payload.paths.map(shellQuote).join(' ') + ' ')
      term.focus()
    }
  })

  term.focus()
  return {
    focus: () => term.focus(),
    dispose() {
      ro.disconnect()
      unlistenDrop()
      subs.forEach((s) => s.dispose())
      if (frame) cancelAnimationFrame(frame)
      if (fitFrame) cancelAnimationFrame(fitFrame)
      void commands.ptyClose(id)
      term.dispose()
    },
  }
}
