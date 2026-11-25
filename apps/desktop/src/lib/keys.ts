/**
 * Keyboard rule: AgentCode claims only Cmd shortcuts. Every Ctrl / Option / Esc /
 * Shift+Tab combo is left to xterm, which encodes it and sends it raw to the PTY.
 * Returning false makes xterm ignore the event so the macOS menu (Copy/Paste/Quit) gets it.
 */
export function xtermHandlesKey(ev: Pick<KeyboardEvent, 'metaKey'>): boolean {
  return !ev.metaKey
}
