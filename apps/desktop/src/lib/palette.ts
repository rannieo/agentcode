import { label } from './keys.ts'

/** Command palette actions: menu ids (src-tauri/src/menu.rs), run through App.vue's onMenu. */
export type Action = { id: string; name: string; key: string }

export function actions(mac: boolean): Action[] {
  const k = (c: string) => label(c, mac)
  return [
    { id: 'new-session', name: 'New Session', key: k('T') },
    { id: 'add-project', name: 'Add Project…', key: k('O') },
    { id: 'close-session', name: 'Close Session', key: k('W') },
    { id: 'split-right', name: 'Split Right', key: k('D') },
    { id: 'split-down', name: 'Split Down', key: mac ? '⇧⌘D' : 'Ctrl+Shift+E' },
    { id: 'toggle-panel', name: 'Changes and Activity', key: k('\\') },
    { id: 'review-changes', name: 'Review Changes', key: k('G') },
    { id: 'settings', name: 'Settings…', key: k(',') },
    { id: 'show-guide', name: 'Getting Started', key: '' },
  ]
}

/** Every space-separated word of the query appears somewhere in the text (case-insensitive). */
export function matches(query: string, text: string): boolean {
  const t = text.toLowerCase()
  return query.toLowerCase().split(/\s+/).every((w) => t.includes(w))
}
