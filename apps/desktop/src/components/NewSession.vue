<script setup lang="ts">
import { computed, nextTick, onMounted, ref, useTemplateRef, watch } from 'vue'
import { addProject, agentName, app, closePanel, newSession, type Agent } from '../lib/app.ts'

// Keyboard-first: Cmd+T, Enter (project), Enter (agent) starts Claude in the current project.
const panel = app.panel!
const step = ref<'project' | 'agent'>(panel.skipProject && panel.projectId !== null ? 'agent' : 'project')
const filter = ref('')
const projectId = ref(panel.projectId)
const agents: Agent[] = ['claude', 'codex', 'shell']
const agent = ref<Agent>('claude')
// Bypass default: on for Claude, off for Codex (its flag also disables the sandbox).
const bypass = ref(true)
watch(agent, (a) => (bypass.value = a === 'claude'))

const filterInput = useTemplateRef<HTMLInputElement>('filterInput')
const agentBox = useTemplateRef<HTMLDivElement>('agentBox')

const matches = computed(() => {
  const f = filter.value.toLowerCase()
  return app.projects.filter((p) => p.name.toLowerCase().includes(f) || p.path.toLowerCase().includes(f))
})
const highlighted = ref(Math.max(0, matches.value.findIndex((p) => p.id === projectId.value)))
watch(filter, () => (highlighted.value = 0))
const projectName = computed(() => app.projects.find((p) => p.id === projectId.value)?.name)

async function focusStep() {
  await nextTick()
  if (step.value === 'project') filterInput.value?.focus()
  else agentBox.value?.focus()
}
onMounted(focusStep)
watch(step, focusStep)

function onProjectKey(e: KeyboardEvent) {
  const n = matches.value.length
  if (e.key === 'ArrowDown' && n) highlighted.value = (highlighted.value + 1) % n
  else if (e.key === 'ArrowUp' && n) highlighted.value = (highlighted.value - 1 + n) % n
  else if (e.key === 'Enter' && n) pick(matches.value[highlighted.value].id)
  else if (e.key === 'Escape') void closePanel()
  else return
  e.preventDefault()
}

function pick(id: number) {
  projectId.value = id
  step.value = 'agent'
}

function onAgentKey(e: KeyboardEvent) {
  const i = agents.indexOf(agent.value)
  const key = e.key.toLowerCase()
  if (e.key === 'ArrowDown' || e.key === 'ArrowRight') agent.value = agents[(i + 1) % agents.length]
  else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') agent.value = agents[(i + agents.length - 1) % agents.length]
  else if (key === 'c') agent.value = 'claude'
  else if (key === 'x') agent.value = 'codex'
  else if (key === 's') agent.value = 'shell'
  else if (key === 'b' && agent.value !== 'shell') bypass.value = !bypass.value
  else if (e.key === 'Enter') void submit()
  else if (e.key === 'Escape') void closePanel()
  else if (e.key === 'Backspace' && !panel.skipProject) step.value = 'project'
  else return
  e.preventDefault()
}

async function submit() {
  if (projectId.value !== null) await newSession(projectId.value, agent.value, bypass.value && agent.value !== 'shell')
}
</script>

<template>
  <div class="absolute inset-x-0 top-6 z-10 mx-auto w-[26rem] rounded-lg border border-zinc-700 bg-zinc-900 text-sm text-zinc-200">
    <div v-if="!app.projects.length" class="p-4 text-center">
      <p class="text-zinc-400">No projects yet.</p>
      <button class="mt-3 rounded bg-zinc-800 px-3 py-1 hover:bg-zinc-700" @click="addProject()">Add project…</button>
      <p class="mt-3 text-xs text-zinc-500">or drop a folder on the sidebar · Esc to close</p>
    </div>

    <div v-else-if="step === 'project'">
      <input
        ref="filterInput"
        v-model="filter"
        class="w-full rounded-t-lg border-b border-zinc-800 bg-transparent px-3 py-2 outline-none placeholder:text-zinc-500"
        placeholder="Project…"
        spellcheck="false"
        @keydown="onProjectKey"
        @blur="filterInput?.focus()"
      />
      <ul class="max-h-64 overflow-y-auto py-1">
        <li
          v-for="(p, i) in matches"
          :key="p.id"
          class="flex cursor-default items-baseline gap-2 px-3 py-1"
          :class="i === highlighted ? 'bg-zinc-800 text-zinc-100' : 'text-zinc-400'"
          @mousedown.prevent="pick(p.id)"
        >
          <span>{{ p.name }}</span>
          <span class="truncate text-xs text-zinc-600">{{ p.path }}</span>
        </li>
        <li v-if="!matches.length" class="px-3 py-1 text-zinc-500">No match</li>
      </ul>
    </div>

    <div v-else ref="agentBox" tabindex="0" class="p-3 outline-none" @keydown="onAgentKey">
      <p class="mb-2 text-xs text-zinc-500">New session in <span class="text-zinc-300">{{ projectName }}</span></p>
      <div class="flex gap-2">
        <button
          v-for="a in agents"
          :key="a"
          class="flex-1 rounded border px-2 py-1.5"
          :class="a === agent ? 'border-zinc-500 bg-zinc-800 text-zinc-100' : 'border-zinc-800 text-zinc-400'"
          @mousedown.prevent="agent = a"
        >
          {{ agentName[a] }} <span class="text-xs text-zinc-600">{{ a === 'claude' ? 'C' : a === 'codex' ? 'X' : 'S' }}</span>
        </button>
      </div>
      <label v-if="agent !== 'shell'" class="mt-3 flex items-center gap-2 text-xs" :class="bypass ? 'text-red-400' : 'text-zinc-400'" @mousedown.prevent="bypass = !bypass">
        <input type="checkbox" :checked="bypass" class="accent-red-500" tabindex="-1" @click.prevent />
        Start in permission bypass <span class="text-zinc-600">B</span>
      </label>
      <p class="mt-3 text-xs text-zinc-500">Enter start · Esc cancel<template v-if="!panel.skipProject"> · ⌫ back</template></p>
    </div>
  </div>
</template>
