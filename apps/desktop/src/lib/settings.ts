import type { Agent } from '../bindings.ts'

export type Theme = 'dark' | 'light' | 'system'
export type Settings = { optionAsMeta: boolean; defaultAgent: Agent; theme: Theme }
export const defaultSettings = (): Settings => ({ optionAsMeta: false, defaultAgent: 'claude', theme: 'dark' })

/** Saved settings, field by field: unknown or bad values fall back to the defaults. */
export function parseSettings(json: string | null): Settings {
  const d = defaultSettings()
  let raw: Partial<Record<keyof Settings, unknown>> = {}
  try {
    raw = JSON.parse(json ?? '{}') ?? {}
  } catch {
    // Corrupt: defaults.
  }
  const agents: Agent[] = ['claude', 'codex', 'shell']
  return {
    optionAsMeta: typeof raw.optionAsMeta === 'boolean' ? raw.optionAsMeta : d.optionAsMeta,
    defaultAgent: agents.find((a) => a === raw.defaultAgent) ?? d.defaultAgent,
    theme: raw.theme === 'light' || raw.theme === 'system' ? raw.theme : d.theme,
  }
}
