/**
 * Keyboard rule: AgentCode claims only its own shortcuts and leaves everything else to xterm,
 * which encodes it and sends it raw to the PTY (Ctrl / Option / Esc / Shift+Tab combos).
 * macOS: only Cmd shortcuts. Linux: only Ctrl+Shift+{T,O,W,D,E,G,K,C,V,Q,\,,} and Alt+1–9, so
 * plain Ctrl (interrupt, EOF, delete word...) always reaches the CLI.
 * Returning false makes xterm ignore the event so the native menu gets it.
 */
export const IS_MAC = typeof navigator === 'undefined' || /Mac/.test(navigator.userAgent)

type Key = Pick<KeyboardEvent, 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'code'>

export function xtermHandlesKey(ev: Key, mac = IS_MAC): boolean {
  if (mac) return !ev.metaKey
  const ctrlShift = ev.ctrlKey && ev.shiftKey && !ev.altKey && /^(Key[TOWDEGKCVQ]|Backslash|Comma)$/.test(ev.code)
  const altDigit = ev.altKey && !ev.ctrlKey && !ev.shiftKey && /^Digit[1-9]$/.test(ev.code)
  return !(ctrlShift || altDigit)
}

/** Shortcut labels in the UI: `label('T')` is ⌘T on macOS, Ctrl+Shift+T on Linux. */
export const label = (k: string, mac = IS_MAC) => (mac ? `⌘${k}` : `Ctrl+Shift+${k}`)
/** Changes file list (a listbox): the row a navigation key moves to, or null for other keys. */
export function listMove(key: string, i: number, n: number): number | null {
  if (!n) return null
  if (key === 'ArrowDown') return Math.min(i + 1, n - 1)
  if (key === 'ArrowUp') return Math.max(i - 1, 0)
  if (key === 'Home') return 0
  if (key === 'End') return n - 1
  return null
}

export const sessionLabel = (n: number, mac = IS_MAC) => (mac ? `⌘${n}` : `Alt+${n}`)
