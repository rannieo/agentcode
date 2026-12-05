<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref, shallowRef, triggerRef, useTemplateRef, watch } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { commands, type ToolEvent_Serialize as ToolEvent } from '../bindings.ts'
import { app, serial, type Session } from '../lib/app.ts'

// Tool calls from the CLI's own transcript (Claude) or rollout (Codex); AgentCode keeps
// nothing. Newest at the bottom.
const props = defineProps<{ session: Session }>()
const id = props.session.id
const KEEP = 500

type Row = { id: string; tool: string; target: string; start: string; end?: string; ok?: boolean }
const rows = shallowRef<Row[]>([])
const byId = new Map<string, Row>()
const missing = ref(false)
const list = useTemplateRef<HTMLDivElement>('list')

async function apply(events: ToolEvent[]) {
  const el = list.value
  const atBottom = !el || el.scrollHeight - el.scrollTop - el.clientHeight < 24
  for (const e of events) {
    const row = byId.get(e.id)
    if (e.tool !== null) {
      if (row) Object.assign(row, { tool: e.tool, target: e.target ?? '' })
      else {
        const r: Row = { id: e.id, tool: e.tool, target: e.target ?? '', start: e.at }
        byId.set(e.id, r)
        rows.value.push(r)
      }
    } else if (row) Object.assign(row, { end: e.at, ok: e.ok ?? true })
  }
  if (rows.value.length > KEEP) {
    for (const r of rows.value.splice(0, rows.value.length - KEEP)) byId.delete(r.id)
  }
  triggerRef(rows)
  await nextTick()
  if (atBottom && list.value) list.value.scrollTop = list.value.scrollHeight
}

async function load() {
  const events = await serial(() => commands.activityWatch(id, true)).catch(() => null)
  missing.value = events === null
  if (events) await apply(events)
}

let unlisten: (() => void) | undefined
onMounted(async () => {
  unlisten = await listen<{ id: number; events: ToolEvent[] }>('activity', ({ payload }) => payload.id === id && void apply(payload.events))
  if (props.session.agent !== 'shell') void load()
})
onUnmounted(() => {
  unlisten?.()
  void serial(() => commands.activityWatch(id, false))
})
// No transcript yet (nothing sent, or Codex not bound): look again once the session moves.
watch(
  () => app.activity[id],
  () => missing.value && void load(),
)

function duration(r: Row) {
  if (!r.end) return ''
  const ms = Date.parse(r.end) - Date.parse(r.start)
  if (!(ms >= 0)) return ''
  return ms < 1000 ? `${ms}ms` : ms < 60_000 ? `${(ms / 1000).toFixed(1)}s` : `${Math.round(ms / 60_000)}m`
}
</script>

<template>
  <p v-if="session.agent === 'shell'" class="p-3 text-zinc-500">Shell sessions have no tool activity.</p>
  <p v-else-if="missing" class="p-3 text-zinc-500">No activity yet.</p>
  <div v-else ref="list" class="min-h-0 flex-1 overflow-y-auto py-1">
    <p v-if="!rows.length" class="px-3 py-2 text-zinc-500">No tool calls yet.</p>
    <!-- Note: content-visibility skips off-screen rows natively; at most KEEP rows. -->
    <div
      v-for="r in rows"
      :key="r.id"
      class="flex items-baseline gap-2 px-2 py-0.5 [contain-intrinsic-size:auto_20px] [content-visibility:auto]"
      :title="r.target"
    >
      <span class="w-3 shrink-0 text-center" :class="r.ok === undefined ? 'text-zinc-500' : r.ok ? 'text-green-400' : 'text-red-400'">
        {{ r.ok === undefined ? '·' : r.ok ? '✓' : '✕' }}
      </span>
      <span class="shrink-0 text-zinc-300">{{ r.tool }}</span>
      <span class="min-w-0 flex-1 truncate font-mono text-[11px] text-zinc-500">{{ r.target }}</span>
      <span class="shrink-0 text-[11px] text-zinc-600">{{ duration(r) }}</span>
    </div>
  </div>
</template>
