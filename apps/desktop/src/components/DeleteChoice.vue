<script setup lang="ts">
import { onMounted, ref, useTemplateRef } from 'vue'
import type { Cleanup, Losses } from '../bindings.ts'

// Deleting a session (or project) that has its own worktree. Enter keeps everything;
// anything that would lose work needs a second click.
const props = defineProps<{ what: string; losses: Losses | null; error: string }>()
const emit = defineEmits<{ pick: [cleanup: Cleanup, force: boolean]; cancel: [] }>()
const box = useTemplateRef<HTMLDivElement>('box')
onMounted(() => box.value?.focus())

const options: { cleanup: Cleanup; label: string }[] = [
  { cleanup: 'keep', label: 'Keep worktree and branch' },
  { cleanup: 'worktree', label: 'Delete worktree, keep branch' },
  { cleanup: 'both', label: 'Delete worktree and branch' },
]

const count = (n: number, what: string) => `${n} ${what}${n === 1 ? '' : 's'}`
function risk(c: Cleanup): string {
  const l = props.losses
  if (!l || c === 'keep') return ''
  const parts: string[] = []
  if (l.uncommitted) parts.push(count(l.uncommitted, 'uncommitted file'))
  if (c === 'both' && l.unmerged) parts.push(`${count(l.unmerged, 'commit')} only on this branch`)
  return parts.join(' · ')
}
function note(c: Cleanup): string {
  if (c === 'keep') return 'Removes it from AgentCode only'
  if (props.error) return 'Unavailable'
  if (!props.losses) return 'Checking…'
  return risk(c) || 'Nothing unsaved'
}
const enabled = (c: Cleanup) => c === 'keep' || (!!props.losses && !props.error)

const confirming = ref<Cleanup | null>(null)
function choose(c: Cleanup) {
  if (!enabled(c)) return
  const r = risk(c)
  if (r && confirming.value !== c) return void (confirming.value = c)
  emit('pick', c, !!r)
}

function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter') choose('keep')
  else if (e.key === 'Escape') emit('cancel')
  else return
  e.preventDefault()
}
</script>

<template>
  <div
    ref="box"
    tabindex="-1"
    class="mx-2 my-1 rounded border border-zinc-700 bg-zinc-900 p-1.5 text-xs outline-none"
    @keydown="onKey"
    @mousedown.stop
    @click.stop
  >
    <p class="px-1 pb-1 text-zinc-300">Delete {{ what }}</p>
    <button
      v-for="o in options"
      :key="o.cleanup"
      class="block w-full rounded px-1.5 py-1 text-left disabled:opacity-50"
      :class="confirming === o.cleanup ? 'bg-red-500/15 text-red-300' : 'text-zinc-200 hover:bg-zinc-800'"
      :disabled="!enabled(o.cleanup)"
      @mousedown.prevent
      @click="choose(o.cleanup)"
    >
      <span class="flex items-baseline justify-between gap-2">
        <span>{{ confirming === o.cleanup ? 'Click again to delete' : o.label }}</span>
        <span v-if="o.cleanup === 'keep'" class="text-zinc-600">⏎</span>
      </span>
      <span class="block text-[11px]" :class="risk(o.cleanup) ? 'text-amber-300' : 'text-zinc-500'">{{ note(o.cleanup) }}</span>
    </button>
    <p v-if="error" class="px-1 pt-1 break-words text-red-400">{{ error }}</p>
    <button class="px-1.5 pt-1 text-zinc-500 hover:text-zinc-300" @mousedown.prevent @click="emit('cancel')">Cancel · Esc</button>
  </div>
</template>
