<script setup lang="ts">
import { label as keyLabel, sessionLabel } from '../lib/keys.ts'
import { computed, ref } from 'vue'
import { commands, type Losses } from '../bindings.ts'
import {
  addProject,
  agentName,
  app,
  deleteProject,
  deleteSession,
  focusPane,
  openPanel,
  orderedSessions,
  setConfig,
  show,
  type AgentConfig,
  type Cleanup,
  live,
} from '../lib/app.ts'
import { clamp, drag } from '../lib/drag.ts'
import DeleteChoice from './DeleteChoice.vue'

const glyph = { claude: '✳', codex: '◎', shell: '$' } as const
const activityLabel = { working: 'Working', needs: 'Needs you', done: 'Done', idle: 'Interrupted' } as const

function label(id: number) {
  if (app.status[id] !== 'running') return 'Stopped'
  const a = app.activity[id]
  return a ? activityLabel[a] : 'Running'
}

/** Pinned at the top; the rows themselves never move, so ⌘1-9 stay put. */
const needing = computed(() => orderedSessions().filter((s) => app.status[s.id] === 'running' && app.activity[s.id] === 'needs'))
const projectName = (id: number) => app.projects.find((p) => p.id === id)?.name ?? ''

async function chooseConfig(c: AgentConfig, event: Event) {
  const select = event.currentTarget as HTMLSelectElement
  select.disabled = true
  try {
    await setConfig(c, select.value)
  } finally {
    select.value = c.selected
    select.disabled = false
  }
}

// Two-click delete: first click arms, second confirms. Never deletes on one click.
const armed = ref<string | null>(null)
function confirmThen(key: string, action: () => void) {
  if (armed.value === key) {
    armed.value = null
    action()
  } else armed.value = key
}

// Sessions with their own worktree ask what to remove (DeleteChoice); the rest just go.
type Choice = { kind: 's' | 'p'; id: number; losses: Losses | null; error: string }
const choice = ref<Choice | null>(null)
const hasWorktrees = (projectId: number) => app.sessions.some((s) => s.project_id === projectId && s.branch)

async function openChoice(kind: Choice['kind'], id: number) {
  const c: Choice = { kind, id, losses: null, error: '' }
  choice.value = c
  try {
    const losses = await (kind === 's' ? commands.sessionLosses(id) : commands.projectLosses(id))
    if (choice.value?.kind === kind && choice.value.id === id) choice.value.losses = losses
  } catch (e) {
    if (choice.value?.kind === kind && choice.value.id === id) choice.value.error = String(e)
  }
}

function closeChoice() {
  choice.value = null
  void focusPane(app.layout.focus)
}

function pick(cleanup: Cleanup, force: boolean) {
  const c = choice.value
  closeChoice()
  if (c?.kind === 's') void deleteSession(c.id, cleanup, force)
  else if (c) void deleteProject(c.id, cleanup, force)
}

/** Cmd+N hint for the first nine sessions in sidebar order. */
const shortcut = computed(() => new Map(orderedSessions().slice(0, 9).map((s, i) => [s.id, i + 1])))
const shown = computed(() => new Set(app.layout.panes))

function resizeSidebar(e: PointerEvent) {
  const x0 = e.clientX
  const w0 = app.layout.sidebar
  drag(
    e,
    (m) => (live.sidebar = clamp(w0 + m.clientX - x0, 180, 400)),
    () => {
      if (live.sidebar !== null) app.layout.sidebar = Math.round(live.sidebar)
      live.sidebar = null
    },
  )
}
</script>

<template>
  <aside
    data-drop="sidebar"
    class="relative flex h-full shrink-0 flex-col border-r border-zinc-800 text-sm"
    :style="{ width: `${live.sidebar ?? app.layout.sidebar}px` }"
    @mouseleave="armed = null"
  >
    <div
      class="absolute inset-y-0 -right-1 z-10 w-2 cursor-col-resize"
      title="Drag to resize · double-click to reset"
      @pointerdown.prevent="resizeSidebar"
      @dblclick="app.layout.sidebar = 240"
    />
    <header class="flex items-center justify-between px-3 pt-3 pb-1 text-xs text-zinc-500">
      <span>Projects</span>
      <button class="rounded px-1.5 py-0.5 hover:bg-zinc-800 hover:text-zinc-300" :title="`Add project (${keyLabel('O')})`" @mousedown.prevent @click="addProject()">
        + Add
      </button>
    </header>

    <div class="min-h-0 flex-1 overflow-y-auto pb-3">
      <p v-if="!app.projects.length" class="px-3 py-2 text-xs text-zinc-500">Drop a folder here, or click Add.</p>

      <section v-if="needing.length" class="mx-2 mt-2 rounded border border-amber-400/30 bg-amber-400/5 py-1">
        <p class="px-2 pb-0.5 text-[11px] font-medium text-amber-300">Needs you</p>
        <div
          v-for="s in needing"
          :key="s.id"
          class="flex cursor-default items-center gap-2 px-2 py-0.5 text-zinc-200 hover:bg-amber-400/10"
          @mousedown.prevent
          @click="show(s.id)"
        >
          <span class="w-3 shrink-0 text-center text-amber-300">{{ glyph[s.agent] }}</span>
          <span class="min-w-0 flex-1 truncate" :title="s.title">{{ s.title }}</span>
          <span class="shrink-0 truncate text-[10px] text-zinc-500">{{ projectName(s.project_id) }}</span>
        </div>
      </section>

      <section v-for="p in app.projects" :key="p.id" class="mt-2">
        <div class="group flex items-center gap-1 px-3 py-1 text-xs text-zinc-400" :title="p.path">
          <span class="truncate font-medium">{{ p.name }}</span>
          <button class="ml-auto rounded px-1 opacity-0 group-hover:opacity-100 hover:bg-zinc-800" title="New session" @mousedown.prevent @click="openPanel(p.id)">+</button>
          <button
            class="rounded px-1 hover:bg-zinc-800"
            :class="armed === `p${p.id}` ? 'text-red-400' : 'opacity-0 group-hover:opacity-100'"
            title="Remove project and its sessions from AgentCode"
            @mousedown.prevent
            @click="confirmThen(`p${p.id}`, () => (hasWorktrees(p.id) ? openChoice('p', p.id) : deleteProject(p.id)))"
          >
            {{ armed === `p${p.id}` ? 'remove?' : '×' }}
          </button>
        </div>

        <DeleteChoice
          v-if="choice?.kind === 'p' && choice.id === p.id"
          :what="`${p.name} and its sessions`"
          :losses="choice.losses"
          :error="choice.error"
          @pick="pick"
          @cancel="closeChoice"
        />

        <!-- Note: content-visibility skips off-screen rows natively; real virtualization if lists get huge. -->
        <template v-for="s in app.sessions.filter((x) => x.project_id === p.id)" :key="s.id">
        <div
          class="group flex cursor-default items-center gap-2 py-1 pr-2 pl-4 [contain-intrinsic-size:auto_28px] [content-visibility:auto]"
          :class="shown.has(s.id) ? 'bg-zinc-800/70 text-zinc-100' : 'text-zinc-400 hover:bg-zinc-900'"
          @mousedown.prevent
          @click="show(s.id)"
        >
          <span class="w-3 shrink-0 text-center text-zinc-500">{{ glyph[s.agent] }}</span>
          <div class="min-w-0 flex-1">
            <div class="truncate" :title="s.title">{{ s.title }}</div>
            <p class="flex flex-wrap items-baseline gap-x-1.5 text-[11px] leading-4 text-zinc-400">
              <span :class="label(s.id) === 'Needs you' ? 'font-medium text-amber-300' : ''">{{ label(s.id) }}</span>
              <span v-if="s.bypass" class="text-amber-300" title="This session is configured to start with permission bypass">Bypass enabled</span>
              <span v-if="s.branch" class="max-w-full truncate text-zinc-500" :title="`Worktree: ${s.cwd}`">⎇ {{ s.branch }}</span>
            </p>
          </div>
          <span class="ml-auto shrink-0 text-[10px] text-zinc-600 group-hover:hidden">{{ shortcut.get(s.id) ? sessionLabel(shortcut.get(s.id)!) : '' }}</span>
          <button
            class="shrink-0 rounded px-1 text-xs hover:bg-zinc-700"
            :class="armed === `s${s.id}` ? 'text-red-400' : 'hidden group-hover:block'"
            title="Delete session"
            @click.stop="confirmThen(`s${s.id}`, () => (s.branch ? openChoice('s', s.id) : deleteSession(s.id)))"
          >
            {{ armed === `s${s.id}` ? 'delete?' : '×' }}
          </button>
        </div>
        <DeleteChoice
          v-if="choice?.kind === 's' && choice.id === s.id"
          :what="s.title"
          :losses="choice.losses"
          :error="choice.error"
          @pick="pick"
          @cancel="closeChoice"
        />
        </template>
      </section>
    </div>

    <footer class="border-t border-zinc-800 px-3 py-2 text-xs text-zinc-500">
      <p class="mb-1">Accounts for new sessions</p>
      <label v-for="c in app.configs" :key="c.agent" class="flex items-center justify-between gap-2 py-0.5">
        <span>{{ agentName[c.agent] }}</span>
        <select
          :value="c.selected"
          :disabled="c.options.length < 2 && c.options.includes(c.selected)"
          :title="`Config folder ${agentName[c.agent]} uses. Sessions already created keep theirs.`"
          class="max-w-36 min-w-0 rounded border border-zinc-700 bg-zinc-900 px-1 py-0.5 text-zinc-300 focus-visible:outline-1 disabled:border-transparent disabled:bg-transparent disabled:appearance-none"
          @change="chooseConfig(c, $event)"
        >
          <option v-if="!c.options.includes(c.selected)" :value="c.selected" disabled>~/{{ c.selected }} (missing)</option>
          <option v-for="o in c.options" :key="o" :value="o">~/{{ o }}</option>
        </select>
      </label>
    </footer>

    <p v-if="app.error" class="border-t border-zinc-800 px-3 py-2 text-xs break-words text-red-400">{{ app.error }}</p>
  </aside>
</template>
