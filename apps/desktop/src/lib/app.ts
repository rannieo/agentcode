import { nextTick, reactive, watch } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { commands, type Agent, type AgentConfig, type Cleanup, type Project, type Session_Serialize as Session } from '../bindings.ts'
import { TermView, shellQuote } from './terminal.ts'
import { defaultSettings, parseSettings } from './settings.ts'
import { clamp } from './drag.ts'

export type { Agent, AgentConfig, Cleanup, Project, Session }
/** Right panel (⌘\\): follows the focused pane. */
export type Side = { open: boolean; tab: 'changes' | 'activity'; width: number }
/** ratio: the first pane's share of a split. sidebar: its width in px. */
type Layout = { panes: (number | null)[]; dir: 'row' | 'col'; focus: number; side: Side; ratio: number; sidebar: number }
const defaultSide = (): Side => ({ open: false, tab: 'changes', width: 440 })
export type { Settings, Theme } from './settings.ts'
/** What the agent is doing, from the step 4 observer (src-tauri/src/observer.rs). */
export type Activity = 'working' | 'needs' | 'done' | 'idle'

/** UI metadata only. Terminal bytes never pass through here (perf rule 2). */
export const app = reactive({
  projects: [] as Project[],
  /** Config folders found per agent and the one new sessions use (one account per tool). */
  configs: [] as AgentConfig[],
  sessions: [] as Session[],
  /** Sessions with a terminal this run. Absent = not started since launch (placeholder). */
  status: {} as Record<number, 'running' | 'exited'>,
  activity: {} as Record<number, Activity>,
  layout: { panes: [null], dir: 'row', focus: 0, side: defaultSide(), ratio: 0.5, sidebar: 240 } as Layout,
  /** New-session panel; projectId preselects a project, skipProject jumps to the agent step. */
  panel: null as null | { projectId: number | null; skipProject: boolean },
  /** ⌘K command palette. */
  palette: false,
  /** ⌘, settings panel. */
  settingsOpen: false,
  settings: defaultSettings(),
  /** The theme in effect: settings.theme with System resolved. */
  theme: 'dark' as 'dark' | 'light',
  /** ⌘G asked for keyboard focus in the Changes list; ChangesTab takes it once its files load. */
  review: false,
  /** Help → Getting Started reopened the guide (it also shows while there are no sessions). */
  guide: false,
  error: '',
})

/** Sizes while a resize handle is held; saved to the layout on release, not on every move. */
export const live = reactive({ ratio: null as number | null, sidebar: null as number | null })

// Plain (non-reactive) registries: xterm instances and the pane elements that host them.
const views = new Map<number, TermView>()
const hosts: (HTMLElement | null)[] = [null, null]

export const agentName: Record<Agent, string> = { claude: 'Claude', codex: 'Codex', shell: 'Shell' }

/** Sidebar order: projects by name, sessions newest first. Cmd+1-9 index into this. */
export function orderedSessions(): Session[] {
  return app.projects.flatMap((p) => app.sessions.filter((s) => s.project_id === p.id))
}

async function guard<T>(f: () => Promise<T>): Promise<T | undefined> {
  try {
    app.error = ''
    return await f()
  } catch (e) {
    app.error = String(e)
  }
}

export function registerHost(i: number, el: HTMLElement | null) {
  hosts[i] = el
}

/** Attach the views of visible panes, detach the rest (their output is buffered in Rust). */
function sync() {
  const visible = new Set(app.layout.panes)
  for (const [id, v] of views) if (!visible.has(id)) v.detach()
  app.layout.panes.forEach((id, i) => {
    const v = id === null ? undefined : views.get(id)
    if (v && hosts[i]) v.attach(hosts[i]!)
  })
}

export async function focusPane(i: number) {
  app.layout.focus = i
  await nextTick()
  const id = app.layout.panes[i]
  if (id !== null && id !== undefined) views.get(id)?.focus()
}

export async function show(id: number) {
  const other = app.layout.panes.indexOf(id)
  if (other >= 0) return focusPane(other)
  app.layout.panes[app.layout.focus] = id
  await nextTick()
  sync()
  await focusPane(app.layout.focus)
}

export function showIndex(n: number) {
  const s = orderedSessions()[n - 1]
  if (s) void show(s.id)
}

/** Start (resume=false) or resume a session in the pane that shows it. */
export async function start(id: number, resume: boolean) {
  const i = app.layout.panes.indexOf(id)
  const host = hosts[i]
  if (i < 0 || !host) return
  views.get(id)?.dispose()
  views.delete(id)
  app.status[id] = 'running'
  const v = await TermView.start(host, id, resume, () => (app.status[id] = 'exited'), app.settings.optionAsMeta, app.theme)
  views.set(id, v)
  if (!v.alive) app.status[id] = 'exited'
  sync()
}

function dropView(id: number) {
  views.get(id)?.dispose()
  views.delete(id)
  delete app.status[id]
  delete app.activity[id]
}

/** Remove a pane slot; a split collapses back to one pane. */
function vacate(i: number) {
  if (app.layout.panes.length === 2) {
    app.layout.panes.splice(i, 1)
    app.layout.focus = 0
  } else app.layout.panes[i] = null
}

/** Cmd+W: kill the focused pane's session (it stays in the sidebar), or collapse an empty split. */
export async function closeFocused() {
  if (app.palette) return void (app.palette = false)
  if (app.settingsOpen) return void (app.settingsOpen = false)
  if (app.panel) return void (app.panel = null)
  const i = app.layout.focus
  const id = app.layout.panes[i]
  if (id === null && app.layout.panes.length === 1) return
  if (id !== null) dropView(id)
  vacate(i)
  await nextTick()
  sync()
  await focusPane(app.layout.focus)
}

export async function split(dir: 'row' | 'col') {
  app.layout.dir = dir
  if (app.layout.panes.length === 1) {
    app.layout.panes.push(null)
    app.layout.focus = 1
  }
  await nextTick()
  sync()
}

/** Cmd+T (no id): preselect the focused session's project. Sidebar "+": that project, agent step. */
export function openPanel(projectId: number | null = null) {
  app.guide = false
  const current = app.sessions.find((s) => s.id === app.layout.panes[app.layout.focus])
  app.panel = {
    projectId: projectId ?? current?.project_id ?? app.projects[0]?.id ?? null,
    skipProject: projectId !== null,
  }
}

export async function closePanel() {
  app.panel = null
  await focusPane(app.layout.focus)
}

/** Panel watch start/stop calls run one at a time, in the order the UI made them. */
let queue: Promise<unknown> = Promise.resolve()
export function serial<T>(f: () => Promise<T>): Promise<T> {
  const p = queue.then(f)
  queue = p.catch(() => {})
  return p
}

/** The session in the focused pane, if any. */
export const focusedSession = () => app.layout.panes[app.layout.focus] ?? null

export function toggleSide() {
  app.layout.side.open = !app.layout.side.open
}

/** ⌘G: open the panel on Changes and move keyboard focus into its file list. */
export function reviewChanges() {
  if (focusedSession() === null) return
  app.layout.side.open = true
  app.layout.side.tab = 'changes'
  app.review = true
}

/** `branch`: a new worktree on that branch. Returns git's error, if any, for the panel to show. */
export async function newSession(projectId: number, agent: Agent, bypass: boolean, branch: string | null): Promise<string | null> {
  const when = new Date().toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  let s: Session
  try {
    s = await commands.sessionCreate(projectId, agent, bypass, `${agentName[agent]} · ${when}`, branch)
  } catch (e) {
    return String(e)
  }
  app.sessions.unshift(s)
  app.panel = null
  app.layout.panes[app.layout.focus] = s.id
  await nextTick()
  sync()
  await start(s.id, false)
  return null
}

/** The terminal goes first, so nothing is still writing into a worktree being removed. */
export async function deleteSession(id: number, cleanup: Cleanup = 'keep', force = false) {
  dropView(id)
  if (!(await guard(async () => (await commands.sessionDelete(id, cleanup, force), true)))) return
  const i = app.layout.panes.indexOf(id)
  if (i >= 0) vacate(i)
  app.sessions = app.sessions.filter((s) => s.id !== id)
  await nextTick()
  sync()
}

function insertProject(p: Project) {
  if (app.projects.some((x) => x.id === p.id)) return
  app.projects.push(p)
  app.projects.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
}

/** Add by path (drag-drop), or via the native folder picker when no path is given. */
export async function addProject(path?: string) {
  const p = await guard(() => (path ? commands.projectAdd(path) : commands.projectPick()))
  if (p) insertProject(p)
}

/** Applies to new sessions; existing ones keep the folder they started with. */
export async function setConfig(c: AgentConfig, name: string) {
  await guard(async () => {
    await commands.configSet(c.agent, name)
    c.selected = name
  })
}

export async function deleteProject(id: number, cleanup: Cleanup = 'keep', force = false) {
  for (const s of app.sessions.filter((s) => s.project_id === id)) dropView(s.id)
  if (!(await guard(async () => (await commands.projectDelete(id, cleanup, force), true)))) return
  for (const s of app.sessions.filter((s) => s.project_id === id)) {
    const i = app.layout.panes.indexOf(s.id)
    if (i >= 0) vacate(i)
  }
  app.sessions = app.sessions.filter((s) => s.project_id !== id)
  app.projects = app.projects.filter((p) => p.id !== id)
  await nextTick()
  sync()
}

function focusedView(): TermView | undefined {
  const id = focusedSession()
  return id === null ? undefined : views.get(id)
}

const isTextField = (el: Element | null) =>
  (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) && !el.closest('.xterm')

/** Linux Ctrl+Shift+C: a text field's selection, else the focused terminal's. */
export async function copySelection() {
  const text = isTextField(document.activeElement)
    ? (window.getSelection()?.toString() ?? '')
    : focusedView()?.selection() || window.getSelection()?.toString() || ''
  if (text) await commands.clipboardWrite(text).catch(() => undefined)
}

/** Linux Ctrl+Shift+V: into the focused text field, else the focused terminal. */
export async function pasteClipboard() {
  const text = await commands.clipboardRead().catch(() => '')
  if (!text) return
  if (isTextField(document.activeElement)) document.execCommand('insertText', false, text)
  else focusedView()?.paste(text)
}

/** Paste dropped file paths into the live session in pane `i`. */
export function pastePaths(i: number, paths: string[]) {
  const id = app.layout.panes[i]
  const v = id === null || id === undefined ? undefined : views.get(id)
  if (v?.alive) v.paste(paths.map(shellQuote).join(' ') + ' ')
}

export async function load() {
  void listen<{ id: number; activity: Activity | null }>('session-activity', ({ payload: { id, activity } }) => {
    if (activity) app.activity[id] = activity
    else delete app.activity[id]
  })
  // Notification click: Rust already brought the window forward.
  void listen<number>('show-session', ({ payload }) => void show(payload))
  const st = await guard(() => commands.stateLoad())
  if (!st) return
  app.configs = st.configs
  app.projects = st.projects
  app.sessions = st.sessions
  try {
    const saved = JSON.parse(st.layout ?? 'null') as Layout | null
    const known = new Set(st.sessions.map((s) => s.id))
    if (saved?.panes?.length) {
      const panes = saved.panes.slice(0, 2).map((id) => (id !== null && known.has(id) ? id : null))
      const side = saved.side
      app.layout = {
        panes,
        dir: saved.dir === 'col' ? 'col' : 'row',
        focus: Math.min(saved.focus | 0, panes.length - 1),
        side: {
          open: side?.open === true,
          tab: side?.tab === 'activity' ? 'activity' : 'changes',
          width: clamp(Number(side?.width) || 440, 280, 1200),
        },
        ratio: clamp(Number(saved.ratio) || 0.5, 0.15, 0.85),
        sidebar: clamp(Number(saved.sidebar) || 240, 180, 400),
      }
    }
  } catch {
    // Corrupt layout: keep the default single empty pane.
  }
  watch(
    () => JSON.stringify(app.layout),
    (json) => void commands.layoutSave(json),
  )
  app.settings = parseSettings(st.settings)
  watch(
    () => JSON.stringify(app.settings),
    (json) => void commands.settingsSave(json),
  )
  watch(
    () => app.settings.optionAsMeta,
    (on) => views.forEach((v) => v.setOptionAsMeta(on)),
  )
  watch(() => app.settings.theme, applyTheme, { immediate: true })
  prefersLight.addEventListener('change', applyTheme)
  watch(
    () => app.theme,
    (t) => views.forEach((v) => v.setTheme(t)),
  )
  // Window hidden or minimized: every session buffers in Rust (perf rule 4).
  document.addEventListener('visibilitychange', () => {
    const visible = document.visibilityState === 'visible'
    for (const id of app.layout.panes) if (id !== null) views.get(id)?.setVisible(visible)
  })
}


// The window's appearance drives prefers-color-scheme, so System hands it back to the OS first.
const prefersLight = matchMedia('(prefers-color-scheme: light)')
function applyTheme() {
  const t = app.settings.theme
  void getCurrentWindow()
    .setTheme(t === 'system' ? null : t)
    .catch(() => {})
  app.theme = t === 'system' ? (prefersLight.matches ? 'light' : 'dark') : t
  document.documentElement.dataset.theme = app.theme
}
