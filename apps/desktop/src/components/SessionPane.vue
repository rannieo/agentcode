<script setup lang="ts">
import { label } from '../lib/keys.ts'
import { computed, nextTick, onBeforeUnmount, onMounted, useTemplateRef, watch } from 'vue'
import { app, focusPane, live, registerHost, start } from '../lib/app.ts'
import { clamp, drag } from '../lib/drag.ts'

const props = defineProps<{ index: number }>()
const host = useTemplateRef<HTMLDivElement>('host')
const resumeBtn = useTemplateRef<HTMLButtonElement>('resume')

onMounted(() => registerHost(props.index, host.value))
onBeforeUnmount(() => registerHost(props.index, null))

const session = computed(() => app.sessions.find((s) => s.id === app.layout.panes[props.index]))
const status = computed(() => (session.value ? app.status[session.value.id] : undefined))
const focused = computed(() => app.layout.focus === props.index)
const split = computed(() => app.layout.panes.length > 1)
const resumeLabel = computed(() => (session.value?.agent === 'shell' ? 'Start again' : 'Resume'))

// A pane without a live terminal puts focus on its Resume button, so Enter resumes.
watch(
  [focused, status, session],
  () => void nextTick(() => focused.value && status.value !== 'running' && !app.panel && resumeBtn.value?.focus()),
  { immediate: true },
)

// Split share of this pane; the divider is the second pane's leading edge.
const share = computed(() => {
  const r = live.ratio ?? app.layout.ratio
  return split.value ? { flex: `${props.index === 0 ? r : 1 - r} 1 0` } : undefined
})
function resizeSplit(e: PointerEvent) {
  const box = (e.currentTarget as HTMLElement).closest('main')!.getBoundingClientRect()
  const row = app.layout.dir === 'row'
  drag(
    e,
    (m) => (live.ratio = clamp(row ? (m.clientX - box.left) / box.width : (m.clientY - box.top) / box.height, 0.15, 0.85)),
    () => {
      if (live.ratio !== null) app.layout.ratio = Math.round(live.ratio * 1000) / 1000
      live.ratio = null
    },
  )
}

function resume() {
  const s = session.value
  if (s) void start(s.id, s.agent !== 'shell')
}
</script>

<template>
  <div
    :data-pane-root="index"
    class="relative min-h-0 min-w-0 flex-1 p-2"
    :style="share"
    :class="[
      index > 0 && (app.layout.dir === 'row' ? 'border-l border-zinc-800' : 'border-t border-zinc-800'),
      split && focused && 'ring-1 ring-zinc-700 ring-inset',
    ]"
    @mousedown="focusPane(index)"
  >
    <div ref="host" class="h-full w-full" />
    <div
      v-if="index > 0"
      class="absolute z-10"
      :class="app.layout.dir === 'row' ? 'inset-y-0 -left-1 w-2 cursor-col-resize' : 'inset-x-0 -top-1 h-2 cursor-row-resize'"
      title="Drag to resize · double-click for 50/50"
      @pointerdown.prevent="resizeSplit"
      @mousedown.stop
      @dblclick="app.layout.ratio = 0.5"
    />

    <!-- Not started since launch: nothing auto-starts. -->
    <div v-if="session && !status" class="absolute inset-0 grid place-items-center bg-bg">
      <div class="text-center">
        <p class="text-sm text-zinc-300">{{ session.title }}</p>
        <p class="mt-1 text-xs text-zinc-500">Not running</p>
        <button ref="resume" class="mt-4 rounded bg-zinc-800 px-3 py-1 text-sm text-zinc-100 hover:bg-zinc-700" @click="resume">
          {{ resumeLabel }} ⏎
        </button>
      </div>
    </div>

    <!-- Exited this run: keep its last output readable. -->
    <div v-else-if="session && status === 'exited'" class="absolute inset-x-2 bottom-2 flex items-center gap-3 rounded bg-zinc-900 px-3 py-1.5 text-xs text-zinc-400">
      <span>Exited</span>
      <button ref="resume" class="rounded bg-zinc-800 px-2 py-0.5 text-zinc-100 hover:bg-zinc-700" @click="resume">{{ resumeLabel }} ⏎</button>
    </div>

    <div v-else-if="!session && app.sessions.length" class="absolute inset-0 grid place-items-center text-xs text-zinc-500">
      {{ label('T') }} new session · or pick one in the sidebar
    </div>
  </div>
</template>
