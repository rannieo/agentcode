<script setup lang="ts">
import { computed, nextTick, onMounted, ref, useTemplateRef } from 'vue'
import { commands, type DbInfo } from '../bindings.ts'
import { agentName, app, focusPane, type Agent, type Theme } from '../lib/app.ts'

// ⌘,: keyboard-first. Up/Down pick a row, Left/Right/Space change it, Esc goes back.
const box = useTemplateRef<HTMLDivElement>('box')
const db = ref<DbInfo | null>(null)
const agents = Object.keys(agentName) as Agent[]
const themes: [Theme, string][] = [
  ['dark', 'Dark'],
  ['light', 'Light'],
  ['system', 'System'],
]
const rows = ['theme', 'optionAsMeta', 'defaultAgent', 'clear'] as const
const row = ref(0)

onMounted(async () => {
  box.value?.focus()
  db.value = await commands.dbInfo().catch(() => null)
})

function change(r: (typeof rows)[number], step: number) {
  if (r === 'clear') return void askClear()
  const s = app.settings
  const next = <T,>(list: T[], cur: T) => list[(list.indexOf(cur) + step + list.length) % list.length]
  if (r === 'theme') s.theme = next(themes.map(([t]) => t), s.theme)
  else if (r === 'optionAsMeta') s.optionAsMeta = !s.optionAsMeta
  else s.defaultAgent = agents[(agents.indexOf(s.defaultAgent) + step + agents.length) % agents.length]
}

// Clear database: a typed confirmation that says what goes and what stays.
const confirming = ref(false)
const typed = ref('')
const clearing = ref(false)
const confirmInput = useTemplateRef<HTMLInputElement>('confirmInput')
const counts = computed(() => ({
  projects: app.projects.length,
  sessions: app.sessions.length,
  running: Object.values(app.status).filter((s) => s === 'running').length,
  worktrees: app.sessions.filter((s) => s.branch).length,
}))
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`

async function askClear() {
  confirming.value = true
  typed.value = ''
  await nextTick()
  confirmInput.value?.focus()
}

function cancelClear() {
  confirming.value = false
  box.value?.focus()
}

async function clearDb() {
  if (typed.value.trim().toLowerCase() !== 'clear' || clearing.value) return
  clearing.value = true
  try {
    await commands.dbClear()
    location.reload() // start over from the empty database
  } catch (e) {
    app.error = String(e)
    clearing.value = false
  }
}

function onConfirmKey(e: KeyboardEvent) {
  e.stopPropagation()
  if (e.key === 'Enter') void clearDb()
  else if (e.key === 'Escape') cancelClear()
  else return
  e.preventDefault()
}

function onFocusOut(e: FocusEvent) {
  if (!box.value?.contains(e.relatedTarget as Node | null)) app.settingsOpen = false
}

function close() {
  app.settingsOpen = false
  void focusPane(app.layout.focus)
}

// Esc moves focus to a terminal, so it must preventDefault (WebKit would deliver the keypress there).
function onKey(e: KeyboardEvent) {
  if (e.key === 'ArrowDown') row.value = Math.min(row.value + 1, rows.length - 1)
  else if (e.key === 'ArrowUp') row.value = Math.max(row.value - 1, 0)
  else if (e.key === 'ArrowRight' || e.key === ' ' || e.key === 'Enter') change(rows[row.value], 1)
  else if (e.key === 'ArrowLeft') change(rows[row.value], -1)
  else if (e.key === 'Escape') close()
  else return
  e.preventDefault()
}

const mb = (bytes: number) => `${(bytes / 1024 / 1024).toFixed(1)} MB`
const rowClass = (i: number) => (i === row.value ? 'bg-zinc-800' : '')
</script>

<template>
  <div
    ref="box"
    tabindex="0"
    class="absolute inset-x-0 top-6 z-20 mx-auto w-[30rem] rounded-lg border border-zinc-700 bg-zinc-900 py-2 text-sm text-zinc-200 shadow-xl outline-none"
    @keydown="onKey"
    @focusout="onFocusOut"
  >
    <p class="px-4 pb-2 text-xs text-zinc-500">Settings · ↑↓ choose · ←→ change · Esc close</p>

    <div class="flex items-center gap-3 px-4 py-2" :class="rowClass(0)" @mousedown.prevent="row = 0">
      <div class="flex-1">
        <p>Theme</p>
        <p class="text-xs text-zinc-500">System follows your OS appearance.</p>
      </div>
      <div class="flex shrink-0 gap-1">
        <button
          v-for="[t, name] in themes"
          :key="t"
          tabindex="-1"
          class="rounded px-2 py-0.5 text-xs"
          :class="t === app.settings.theme ? 'bg-zinc-200 text-zinc-900' : 'text-zinc-400 hover:bg-zinc-800'"
          @mousedown.prevent="app.settings.theme = t"
        >
          {{ name }}
        </button>
      </div>
    </div>

    <div class="flex items-center gap-3 px-4 py-2" :class="rowClass(1)" @mousedown.prevent="(row = 1), change('optionAsMeta', 1)">
      <div class="flex-1">
        <p>Option as Meta</p>
        <p class="text-xs text-zinc-500">Option works as Alt in the terminal (Option+B/F jump words), but no longer types characters like € or ñ.</p>
      </div>
      <span class="shrink-0 rounded px-2 py-0.5 text-xs" :class="app.settings.optionAsMeta ? 'bg-zinc-200 text-zinc-900' : 'bg-zinc-800 text-zinc-400'">
        {{ app.settings.optionAsMeta ? 'On' : 'Off' }}
      </span>
    </div>

    <div class="flex items-center gap-3 px-4 py-2" :class="rowClass(2)" @mousedown.prevent="row = 2">
      <div class="flex-1">
        <p>Default agent</p>
        <p class="text-xs text-zinc-500">Preselected in New Session.</p>
      </div>
      <div class="flex shrink-0 gap-1">
        <button
          v-for="a in agents"
          :key="a"
          tabindex="-1"
          class="rounded px-2 py-0.5 text-xs"
          :class="a === app.settings.defaultAgent ? 'bg-zinc-200 text-zinc-900' : 'text-zinc-400 hover:bg-zinc-800'"
          @mousedown.prevent="app.settings.defaultAgent = a"
        >
          {{ agentName[a] }}
        </button>
      </div>
    </div>

    <div class="mt-1 border-t border-zinc-800 px-4 pt-3">
      <p>Database <span class="text-zinc-400">{{ db ? mb(db.bytes ?? 0) : '…' }}</span></p>
      <p class="truncate text-xs text-zinc-500" :title="db?.path">{{ db?.path }}</p>
      <p class="mt-1 text-xs text-zinc-500">Projects, sessions and layout. Deleting a session erases its rows from disk.</p>
    </div>

    <div v-if="!confirming" class="mt-2 flex items-center px-4 py-2" :class="rowClass(3)" @mousedown.prevent="(row = 3), askClear()">
      <p class="flex-1 text-red-400">Clear database…</p>
      <span class="text-xs text-zinc-500">Enter</span>
    </div>
    <div v-else class="mx-4 mt-2 rounded border border-red-500/40 bg-red-500/10 p-3 text-xs">
      <p class="text-sm text-red-400">Erase everything AgentCode has stored?</p>
      <ul class="mt-1 list-disc pl-4 text-zinc-300">
        <li>{{ plural(counts.projects, 'project') }} and {{ plural(counts.sessions, 'session') }} leave AgentCode, with your layout, settings and account choices.</li>
        <li v-if="counts.running">{{ plural(counts.running, 'running session') }} will be ended, with everything they started.</li>
      </ul>
      <p class="mt-2 text-zinc-500">
        Stays on disk: your project folders, the CLIs' own conversation history<template v-if="counts.worktrees"
          >, and {{ plural(counts.worktrees, 'worktree') }} with their branches under ~/.agentcode/worktrees</template
        >. This can't be undone.
      </p>
      <input
        ref="confirmInput"
        v-model="typed"
        class="mt-2 w-full rounded border border-zinc-700 bg-transparent px-2 py-1 text-sm outline-none placeholder:text-zinc-600"
        placeholder="Type clear and press Enter · Esc cancel"
        spellcheck="false"
        :disabled="clearing"
        @keydown="onConfirmKey"
      />
    </div>
  </div>
</template>
