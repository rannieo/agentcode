<script setup lang="ts">
import { computed, onMounted, ref, useTemplateRef, watch } from 'vue'
import { agentName, app, focusPane, orderedSessions, show } from '../lib/app.ts'
import { IS_MAC, sessionLabel } from '../lib/keys.ts'
import { actions, matches } from '../lib/palette.ts'

// ⌘K: sessions first, then every menu action. Enter runs, Esc returns to the terminal.
const emit = defineEmits<{ run: [id: string] }>()
const query = ref('')
const input = useTemplateRef<HTMLInputElement>('input')

type Item = { key: string; name: string; detail: string; hint: string; run: () => void }
const items = computed<Item[]>(() => {
  const project = (id: number) => app.projects.find((p) => p.id === id)?.name ?? ''
  const sessions = orderedSessions().map((s, i) => ({
    key: `s${s.id}`,
    name: s.title,
    detail: [project(s.project_id), agentName[s.agent], s.branch && `⎇ ${s.branch}`].filter(Boolean).join(' · '),
    hint: i < 9 ? sessionLabel(i + 1) : '',
    run: () => void show(s.id),
  }))
  const acts = actions(IS_MAC).map((a) => ({ key: a.id, name: a.name, detail: '', hint: a.key, run: () => emit('run', a.id) }))
  return [...sessions, ...acts].filter((it) => matches(query.value, `${it.name} ${it.detail}`))
})
const highlighted = ref(0)
watch(query, () => (highlighted.value = 0))
onMounted(() => input.value?.focus())

function run(it: Item | undefined) {
  if (!it) return
  app.palette = false
  it.run()
}

function close() {
  app.palette = false
  void focusPane(app.layout.focus)
}

// Enter and Esc move focus to a terminal, so they must preventDefault: WebKit would deliver
// the matching keypress to the newly focused terminal.
function onKey(e: KeyboardEvent) {
  const n = items.value.length
  if (e.key === 'ArrowDown' && n) highlighted.value = (highlighted.value + 1) % n
  else if (e.key === 'ArrowUp' && n) highlighted.value = (highlighted.value - 1 + n) % n
  else if (e.key === 'Enter') run(items.value[highlighted.value])
  else if (e.key === 'Escape') close()
  else return
  e.preventDefault()
}
</script>

<template>
  <div class="absolute inset-x-0 top-6 z-20 mx-auto w-[30rem] rounded-lg border border-zinc-700 bg-zinc-900 text-sm text-zinc-200 shadow-xl">
    <input
      ref="input"
      v-model="query"
      class="w-full rounded-t-lg border-b border-zinc-800 bg-transparent px-3 py-2 outline-none placeholder:text-zinc-500"
      placeholder="Go to session or run a command…"
      spellcheck="false"
      @keydown="onKey"
      @blur="app.palette = false"
    />
    <ul class="max-h-80 overflow-y-auto py-1">
      <li
        v-for="(it, i) in items"
        :key="it.key"
        class="flex cursor-default items-baseline gap-2 px-3 py-1"
        :class="i === highlighted ? 'bg-zinc-800 text-zinc-100' : 'text-zinc-400'"
        @mousedown.prevent="run(it)"
      >
        <span class="shrink-0">{{ it.name }}</span>
        <span class="min-w-0 flex-1 truncate text-xs text-zinc-600">{{ it.detail }}</span>
        <span class="shrink-0 text-xs text-zinc-500">{{ it.hint }}</span>
      </li>
      <li v-if="!items.length" class="px-3 py-1 text-zinc-500">No match</li>
    </ul>
  </div>
</template>
