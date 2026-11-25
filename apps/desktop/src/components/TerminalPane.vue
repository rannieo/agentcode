<script setup lang="ts">
import { onBeforeUnmount, onMounted, useTemplateRef } from 'vue'
import { mountTerminal, type TermHandle } from '../lib/terminal.ts'
import type { Agent } from '../bindings.ts'

const props = defineProps<{ agent: Agent }>()

const el = useTemplateRef<HTMLDivElement>('el')
// Deliberately NOT reactive: the terminal and its byte stream live outside Vue (perf rule 2).
let handle: TermHandle | undefined
let unmounted = false

onMounted(async () => {
  const h = await mountTerminal(el.value!, { agent: props.agent, optionAsMeta: false })
  if (unmounted) h.dispose()
  else handle = h
})

onBeforeUnmount(() => {
  unmounted = true
  handle?.dispose()
})
</script>

<template>
  <div ref="el" class="h-full w-full" />
</template>
