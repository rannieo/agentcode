<script setup lang="ts">
import { computed, ref } from 'vue'
import { app, focusedSession, focusPane, type Side } from '../lib/app.ts'
import ChangesTab from './ChangesTab.vue'
import ActivityTab from './ActivityTab.vue'

// Right panel (⌘\): the focused pane's session. Loaded only when first opened (App.vue).
const side = computed(() => app.layout.side)
const session = computed(() => app.sessions.find((s) => s.id === focusedSession()))
const tabs: { id: Side['tab']; label: string }[] = [
  { id: 'changes', label: 'Changes' },
  { id: 'activity', label: 'Activity' },
]

// Width is saved once, on release (the layout is persisted on every change).
const dragWidth = ref<number | null>(null)
function resize(e: PointerEvent) {
  const handle = e.currentTarget as HTMLElement
  handle.setPointerCapture(e.pointerId)
  const x0 = e.clientX
  const w0 = side.value.width
  const move = (m: PointerEvent) => (dragWidth.value = Math.min(Math.max(w0 + x0 - m.clientX, 280), Math.max(280, innerWidth - 420)))
  const up = () => {
    if (dragWidth.value !== null) side.value.width = Math.round(dragWidth.value)
    dragWidth.value = null
    handle.removeEventListener('pointermove', move)
    handle.removeEventListener('pointerup', up)
  }
  handle.addEventListener('pointermove', move)
  handle.addEventListener('pointerup', up)
}
</script>

<template>
  <!-- Esc anywhere in the panel hands the keyboard back to the terminal (drafts are kept).
       prevent: WebKit follows Esc's keydown with a keypress, which would land in the newly
       focused terminal and reach the CLI (Esc interrupts Claude). -->
  <aside
    class="relative flex shrink-0 flex-col border-l border-zinc-800 text-xs text-zinc-300"
    :style="{ width: `${dragWidth ?? side.width}px` }"
    @keydown.esc.stop.prevent="focusPane(app.layout.focus)"
  >
    <div class="absolute inset-y-0 -left-1 z-10 w-2 cursor-col-resize" @pointerdown.prevent="resize" />
    <header class="flex items-center gap-1 border-b border-zinc-800 px-2 py-1.5">
      <button
        v-for="t in tabs"
        :key="t.id"
        class="rounded px-2 py-0.5"
        :class="side.tab === t.id ? 'bg-zinc-800 text-zinc-100' : 'text-zinc-500 hover:text-zinc-300'"
        @mousedown.prevent
        @click="side.tab = t.id"
      >
        {{ t.label }}
      </button>
      <span class="ml-auto min-w-0 truncate pl-2 text-zinc-500" :title="session?.cwd">{{ session?.branch ? `⎇ ${session.branch}` : session?.title }}</span>
    </header>
    <p v-if="!session" class="p-3 text-zinc-500">No session in the focused pane.</p>
    <ChangesTab v-else-if="side.tab === 'changes'" :key="`c${session.id}`" :session="session" />
    <ActivityTab v-else :key="`a${session.id}`" :session="session" />
  </aside>
</template>
