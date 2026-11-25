<script setup lang="ts">
import { ref } from 'vue'
import TerminalPane from './components/TerminalPane.vue'
import type { Agent } from './bindings.ts'

// Note: throwaway switcher; the sidebar + new-session flow replaces it in step 3.
const agents: Agent[] = ['shell', 'claude', 'codex']
const agent = ref<Agent>('shell')
</script>

<template>
  <main class="flex h-full flex-col">
    <nav class="flex gap-1 px-2 pt-2 text-xs">
      <!-- mousedown.prevent keeps focus in the terminal -->
      <button
        v-for="a in agents"
        :key="a"
        class="rounded px-2 py-1"
        :class="a === agent ? 'bg-zinc-800 text-zinc-100' : 'text-zinc-500 hover:text-zinc-300'"
        @mousedown.prevent
        @click="agent = a"
      >
        {{ a }}
      </button>
    </nav>
    <div class="min-h-0 flex-1 p-2">
      <TerminalPane :key="agent" :agent="agent" />
    </div>
  </main>
</template>
