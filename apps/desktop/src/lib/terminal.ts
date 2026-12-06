import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import { Channel } from '@tauri-apps/api/core'
import { commands } from '../bindings.ts'
import { xtermHandlesKey } from './keys.ts'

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

export const shellQuote = (p: string) => `'${p.replaceAll("'", `'\\''`)}'`

/** pty-host sends an empty chunk when a hidden session's ring buffer overflowed. */
const RESET = Symbol('reset')

/**
 * One session's terminal. Lives outside Vue (perf rule 2): the byte path is
 * Channel.onmessage -> per-frame batch -> term.write(). The container element moves
 * between panes; while detached the PTY is marked hidden so Rust buffers its output.
 */
export class TermView {
  readonly el = document.createElement('div')
  private term: Terminal
  private fit = new FitAddon()
  private webgl?: WebglAddon
  private ro: ResizeObserver
  private ptyId?: number
  private pending: (Uint8Array | typeof RESET)[] = []
  private frame = 0
  private fitFrame = 0
  private subs: { dispose(): void }[] = []
  private disposed = false
  alive = false

  private constructor(opts: { optionAsMeta: boolean }) {
    this.el.className = 'h-full w-full'
    this.term = new Terminal({
      cursorBlink: false, // perf rule 1: a blinking cursor repaints forever
      macOptionIsMeta: opts.optionAsMeta,
      macOptionClickForcesSelection: true,
      fontFamily: 'Menlo, ui-monospace, monospace', // Note: system font until bundled fonts land (step 8)
      fontSize: 13,
      lineHeight: 1.2,
      scrollback: 10_000,
      theme,
      // CLIs opt in to the kitty keyboard protocol themselves (Shift+Enter etc.); we never remap keys.
      vtExtensions: { kittyKeyboard: true },
    })
    this.term.loadAddon(this.fit)
    this.term.attachCustomKeyEventHandler(xtermHandlesKey)
    // ResizeObserver is event-driven; refit at most once per frame.
    this.ro = new ResizeObserver(() => {
      if (!this.fitFrame) this.fitFrame = requestAnimationFrame(() => ((this.fitFrame = 0), this.fitNow()))
    })
  }

  /** Opens a terminal in `host` and starts (or resumes) the session's PTY. */
  static async start(
    host: HTMLElement,
    sessionId: number,
    resume: boolean,
    onExit: (code: number) => void,
  ): Promise<TermView> {
    const v = new TermView({ optionAsMeta: false })
    host.replaceChildren(v.el)
    v.term.open(v.el)
    v.ro.observe(v.el)
    v.loadWebgl()
    v.fitNow()

    const data = new Channel<ArrayBuffer>()
    data.onmessage = (buf) => {
      v.pending.push(buf.byteLength ? new Uint8Array(buf) : RESET)
      if (!v.frame) v.frame = requestAnimationFrame(() => v.flush())
    }
    const exit = new Channel<number>()
    exit.onmessage = (code) => {
      // Our own dispose() killed it (Cmd+W, delete): the session is closed, not "exited".
      if (v.disposed) return
      v.alive = false
      v.term.write(`\r\n\x1b[2m[process exited: ${code}]\x1b[0m\r\n`)
      onExit(code)
    }
    try {
      v.ptyId = await commands.sessionStart(sessionId, resume, v.term.cols, v.term.rows, data, exit)
    } catch (e) {
      v.term.write(`\x1b[31mcould not start: ${String(e)}\x1b[0m\r\n`)
      return v
    }
    v.alive = true
    const id = v.ptyId
    v.subs = [
      v.term.onData((d) => void commands.ptyWrite(id, d)),
      v.term.onBinary((d) => void commands.ptyWriteBinary(id, Array.from(d, (c) => c.charCodeAt(0) & 0xff))),
      v.term.onResize(({ cols, rows }) => void commands.ptyResize(id, cols, rows)),
    ]
    v.term.focus()
    return v
  }

  // Perf rule 3: coalesce chunks that arrive within one frame into a single write.
  private flush() {
    this.frame = 0
    const chunks = this.pending
    this.pending = []
    let run: Uint8Array[] = []
    let reset = false
    const write = () => {
      if (!run.length) return
      if (run.length === 1) this.term.write(run[0])
      else {
        const out = new Uint8Array(run.reduce((n, c) => n + c.length, 0))
        let off = 0
        for (const c of run) {
          out.set(c, off)
          off += c.length
        }
        this.term.write(out)
      }
      run = []
    }
    for (const c of chunks) {
      if (c === RESET) {
        write()
        this.term.reset()
        reset = true
      } else run.push(c)
    }
    write()
    if (reset) this.nudgeSize()
  }

  /** After an overflow reset, make the CLI repaint: resize by one column and back (SIGWINCH). */
  private nudgeSize() {
    if (this.ptyId === undefined) return
    const { cols, rows } = this.term
    void commands.ptyResize(this.ptyId, Math.max(cols - 1, 1), rows).then(() =>
      commands.ptyResize(this.ptyId!, cols, rows),
    )
  }

  private fitNow() {
    // Detached elements measure 0x0; fit() would then pick a bogus size.
    if (this.el.isConnected && this.el.clientWidth) this.fit.fit()
  }

  private loadWebgl() {
    try {
      const webgl = new WebglAddon()
      webgl.onContextLoss(() => (webgl.dispose(), (this.webgl = undefined))) // falls back to the DOM renderer
      this.term.loadAddon(webgl)
      this.webgl = webgl
    } catch {
      // WebGL unavailable: DOM renderer is fine.
    }
  }

  /** Show in `host`: re-acquire a renderer and let Rust flush what it buffered. */
  attach(host: HTMLElement) {
    if (this.el.parentElement !== host) host.replaceChildren(this.el)
    if (!this.webgl) this.loadWebgl()
    this.fitNow()
    this.setVisible(true)
  }

  /** Hide: Rust buffers output, and the WebGL context is released (WebKit caps live contexts). */
  detach() {
    if (!this.el.isConnected) return
    // Removing a focused element fires no blur in WebKit; blur first so a program that asked
    // for focus reports (Codex decides when to ring by it) learns it is no longer on screen.
    this.term.blur()
    this.setVisible(false)
    this.webgl?.dispose()
    this.webgl = undefined
    this.el.remove()
  }

  setVisible(visible: boolean) {
    if (this.alive && this.ptyId !== undefined) void commands.ptySetVisible(this.ptyId, visible)
  }

  focus() {
    this.term.focus()
  }

  paste(text: string) {
    this.term.paste(text)
    this.term.focus()
  }

  selection(): string {
    return this.term.getSelection()
  }

  /** Kills the PTY's process group (if alive) and frees the terminal. */
  dispose() {
    this.disposed = true
    this.ro.disconnect()
    this.subs.forEach((s) => s.dispose())
    if (this.frame) cancelAnimationFrame(this.frame)
    if (this.fitFrame) cancelAnimationFrame(this.fitFrame)
    if (this.alive && this.ptyId !== undefined) void commands.ptyClose(this.ptyId)
    this.alive = false
    this.term.dispose()
    this.el.remove()
  }
}
