<script setup lang="ts">
import { computed, onMounted, useTemplateRef } from 'vue'
import { addProject, app, focusPane, openPanel } from '../lib/app.ts'
import { label, sessionLabel } from '../lib/keys.ts'

// First-run guide: the empty state until the first session exists, and again any time
// from Help → Getting Started. Nothing is stored; each step ticks itself off.
const box = useTemplateRef<HTMLElement>('box')
onMounted(() => app.guide && box.value?.focus())

const steps = computed(() => [
  { title: 'Add a project', done: app.projects.length > 0 },
  { title: 'Start a session', done: app.sessions.length > 0 },
  { title: 'Review and ship', done: false },
])

function close() {
  app.guide = false
  focusPane(app.layout.focus)
}

function newSession() {
  app.guide = false
  openPanel()
}
</script>

<template>
  <section
    ref="box"
    tabindex="-1"
    aria-labelledby="guide-title"
    class="absolute inset-x-0 top-10 z-10 mx-auto w-[30rem] max-w-[calc(100%-2rem)] rounded-lg border border-zinc-700 bg-zinc-900 p-5 text-sm text-zinc-300 outline-none"
    @keydown.esc="app.guide && close()"
  >
    <h2 id="guide-title" class="text-base font-medium text-zinc-100">Getting started</h2>
    <p class="mt-1 text-zinc-500">AgentCode runs the real Claude Code and Codex CLIs. Three steps:</p>

    <ol class="mt-4 space-y-4">
      <li v-for="(s, i) in steps" :key="s.title" class="flex gap-3">
        <span
          class="grid size-5 shrink-0 place-items-center rounded-full border text-[11px]"
          :class="s.done ? 'border-green-500/40 bg-green-500/15 text-green-400' : 'border-zinc-600 text-zinc-400'"
          :aria-label="s.done ? 'Done' : `Step ${i + 1}`"
          >{{ s.done ? '✓' : i + 1 }}</span
        >
        <div class="min-w-0">
          <h3 class="font-medium text-zinc-100">{{ s.title }}</h3>
          <p v-if="i === 0" class="mt-0.5 text-zinc-400">
            A folder you work in. Click <span class="text-zinc-200">+ Add</span>, drag a folder onto the sidebar, or press
            <kbd>{{ label('O') }}</kbd>.
          </p>
          <p v-else-if="i === 1" class="mt-0.5 text-zinc-400">
            Press <kbd>{{ label('T') }}</kbd>, pick the project, then Claude, Codex or a shell. In a git repo the session gets its own
            branch and worktree, so agents don't share a checkout.
          </p>
          <p v-else class="mt-0.5 text-zinc-400">
            Press <kbd>{{ label('\\') }}</kbd> to see what the session changed, or <kbd>{{ label('G') }}</kbd> to review it by
            keyboard: arrows pick a file, Space includes it, Tab reaches the message, Esc returns to the terminal. Then commit,
            push and open the pull request.
          </p>
          <button
            v-if="i === 0 && !s.done"
            class="mt-2 rounded bg-zinc-200 px-2.5 py-1 font-medium text-zinc-900 hover:bg-white"
            @click="addProject()"
          >
            Add project
          </button>
          <button
            v-else-if="i === 1 && !s.done && app.projects.length"
            class="mt-2 rounded bg-zinc-200 px-2.5 py-1 font-medium text-zinc-900 hover:bg-white"
            @click="newSession"
          >
            New session
          </button>
        </div>
      </li>
    </ol>

    <p class="mt-5 border-t border-zinc-800 pt-3 text-xs text-zinc-500">
      Sessions waiting on you are marked <span class="text-amber-300">Needs you</span> and move to the top.
      <kbd>{{ sessionLabel(1) }}</kbd>–<kbd>{{ sessionLabel(9) }}</kbd> switch sessions. Esc, Ctrl+C and Shift+Tab go straight to
      the CLI.
    </p>
    <div class="mt-3 flex items-center justify-between text-xs text-zinc-500">
      <span>Open again from Help → Getting Started.</span>
      <button v-if="app.guide" class="rounded bg-zinc-800 px-2.5 py-1 text-zinc-200 hover:bg-zinc-700" @click="close">Close · Esc</button>
    </div>
  </section>
</template>

<style scoped>
kbd {
  border-radius: 4px;
  background: rgb(39 39 42);
  padding: 0 4px;
  font-family: inherit;
  font-size: 12px;
  color: rgb(228 228 231);
}
</style>
