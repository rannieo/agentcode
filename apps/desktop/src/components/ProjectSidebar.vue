<script setup lang="ts">
import { computed, ref } from 'vue'
import { addProject, app, deleteProject, deleteSession, openPanel, orderedSessions, show } from '../lib/app.ts'

const glyph = { claude: '✳', codex: '◎', shell: '$' } as const

// Two-click delete: first click arms, second confirms. Never deletes on one click.
const armed = ref<string | null>(null)
function confirmThen(key: string, action: () => void) {
  if (armed.value === key) {
    armed.value = null
    action()
  } else armed.value = key
}

/** Cmd+N hint for the first nine sessions in sidebar order. */
const shortcut = computed(() => new Map(orderedSessions().slice(0, 9).map((s, i) => [s.id, i + 1])))
const shown = computed(() => new Set(app.layout.panes))
</script>

<template>
  <aside data-drop="sidebar" class="flex h-full w-60 shrink-0 flex-col border-r border-zinc-800 text-sm" @mouseleave="armed = null">
    <header class="flex items-center justify-between px-3 pt-3 pb-1 text-xs text-zinc-500">
      <span>Projects</span>
      <button class="rounded px-1.5 py-0.5 hover:bg-zinc-800 hover:text-zinc-300" title="Add project (⌘O)" @mousedown.prevent @click="addProject()">
        + Add
      </button>
    </header>

    <div class="min-h-0 flex-1 overflow-y-auto pb-3">
      <p v-if="!app.projects.length" class="px-3 py-2 text-xs text-zinc-500">Drop a folder here, or click Add.</p>

      <section v-for="p in app.projects" :key="p.id" class="mt-2">
        <div class="group flex items-center gap-1 px-3 py-1 text-xs text-zinc-400" :title="p.path">
          <span class="truncate font-medium">{{ p.name }}</span>
          <button class="ml-auto rounded px-1 opacity-0 group-hover:opacity-100 hover:bg-zinc-800" title="New session" @mousedown.prevent @click="openPanel(p.id)">+</button>
          <button
            class="rounded px-1 hover:bg-zinc-800"
            :class="armed === `p${p.id}` ? 'text-red-400' : 'opacity-0 group-hover:opacity-100'"
            title="Remove project and its sessions from AgentCode"
            @mousedown.prevent
            @click="confirmThen(`p${p.id}`, () => deleteProject(p.id))"
          >
            {{ armed === `p${p.id}` ? 'remove?' : '×' }}
          </button>
        </div>

        <!-- Note: content-visibility skips off-screen rows natively; real virtualization if lists get huge. -->
        <div
          v-for="s in app.sessions.filter((x) => x.project_id === p.id)"
          :key="s.id"
          class="group flex cursor-default items-center gap-2 py-1 pr-2 pl-4 [contain-intrinsic-size:auto_28px] [content-visibility:auto]"
          :class="shown.has(s.id) ? 'bg-zinc-800/70 text-zinc-100' : 'text-zinc-400 hover:bg-zinc-900'"
          @mousedown.prevent
          @click="show(s.id)"
        >
          <span class="w-3 shrink-0 text-center text-zinc-500">{{ glyph[s.agent] }}</span>
          <span class="truncate">{{ s.title }}</span>
          <span v-if="s.bypass" class="h-1.5 w-1.5 shrink-0 rounded-full bg-red-500" title="Started in permission bypass" />
          <span class="ml-auto shrink-0 text-[10px] text-zinc-600 group-hover:hidden">{{ shortcut.get(s.id) ? `⌘${shortcut.get(s.id)}` : '' }}</span>
          <span
            class="h-1.5 w-1.5 shrink-0 rounded-full"
            :class="app.status[s.id] === 'running' ? 'bg-green-400' : 'bg-zinc-600'"
            :title="app.status[s.id] === 'running' ? 'running' : 'exited'"
          />
          <button
            class="shrink-0 rounded px-1 text-xs hover:bg-zinc-700"
            :class="armed === `s${s.id}` ? 'text-red-400' : 'hidden group-hover:block'"
            title="Delete session"
            @click.stop="confirmThen(`s${s.id}`, () => deleteSession(s.id))"
          >
            {{ armed === `s${s.id}` ? 'delete?' : '×' }}
          </button>
        </div>
      </section>
    </div>

    <p v-if="app.error" class="border-t border-zinc-800 px-3 py-2 text-xs break-words text-red-400">{{ app.error }}</p>
  </aside>
</template>
