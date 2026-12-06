import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { Channel } from '@tauri-apps/api/core'
import { commands } from '../bindings.ts'
import { xtermHandlesKey } from './keys.ts'

export const termThemes = {
  dark: {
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
  },
  light: {
    background: '#fafafa',
    foreground: '#27272a',
    cursor: '#27272a',
    cursorAccent: '#fafafa',
    selectionBackground: '#d4d4d8',
    black: '#27272a', brightBlack: '#71717a',
    red: '#dc2626', brightRed: '#b91c1c',
    green: '#15803d', brightGreen: '#166534',
    yellow: '#a16207', brightYellow: '#854d0e',
    blue: '#2563eb', brightBlue: '#1d4ed8',
    magenta: '#9333ea', brightMagenta: '#7e22ce',
    cyan: '#0e7490', brightCyan: '#155e75',
    white: '#a1a1aa', brightWhite: '#d4d4d8',
  },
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
  private ro: ResizeObserver
  private ptyId?: number
  private pending: (Uint8Array | typeof RESET)[] = []
  private frame = 0
  private fitFrame = 0
  private subs: { dispose(): void }[] = []
  private disposed = false
  alive = false

  private constructor(opts: { optionAsMeta: boolean; theme: 'dark' | 'light' }) {
    this.el.className = 'h-full w-full'
    this.term = new Terminal({
      cursorBlink: false, // perf rule 1: a blinking cursor repaints forever
      macOptionIsMeta: opts.optionAsMeta,
      macOptionClickForcesSelection: true,
      fontFamily: '"JetBrains Mono", Menlo, ui-monospace, monospace',
      fontSize: 13,
      lineHeight: 1,
      scrollback: 10_000,
      theme: termThemes[opts.theme],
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
    optionAsMeta: boolean,
    theme: 'dark' | 'light',
  ): Promise<TermView> {
    // xterm measures the cell size once at open: the bundled font must be loaded by then.
    await document.fonts.load('13px "JetBrains Mono"')
    const v = new TermView({ optionAsMeta, theme })
    host.replaceChildren(v.el)
    v.term.open(v.el)
    v.ro.observe(v.el)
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

  /** Show in `host` and let Rust flush what it buffered. */
  attach(host: HTMLElement) {
    if (this.el.parentElement !== host) host.replaceChildren(this.el)
    this.fitNow()
    this.setVisible(true)
  }

  /** Hide: Rust buffers output until the session is shown again. */
  detach() {
    if (!this.el.isConnected) return
    // Removing a focused element fires no blur in WebKit; blur first so a program that asked
    // for focus reports (Codex decides when to ring by it) learns it is no longer on screen.
    this.term.blur()
    this.setVisible(false)
    this.el.remove()
  }

  setVisible(visible: boolean) {
    if (this.alive && this.ptyId !== undefined) void commands.ptySetVisible(this.ptyId, visible)
  }

  focus() {
    this.term.focus()
  }

  setOptionAsMeta(on: boolean) {
    this.term.options.macOptionIsMeta = on
  }

  setTheme(theme: 'dark' | 'light') {
    this.term.options.theme = termThemes[theme]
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
