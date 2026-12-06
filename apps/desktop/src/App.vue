<script setup lang="ts">
import { defineAsyncComponent, onMounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { commands } from './bindings.ts'
import ProjectSidebar from './components/ProjectSidebar.vue'
import SessionPane from './components/SessionPane.vue'
import NewSession from './components/NewSession.vue'
import StartGuide from './components/StartGuide.vue'
import CommandPalette from './components/CommandPalette.vue'
import SettingsPanel from './components/SettingsPanel.vue'
import { addProject, app, closeFocused, copySelection, load, openPanel, pasteClipboard, pastePaths, reviewChanges, showIndex, split, toggleSide } from './lib/app.ts'

// Diff viewer, highlighter and timeline load the first time the panel opens (perf rule 8).
const SidePanel = defineAsyncComponent(() => import('./components/SidePanel.vue'))

/** Native menu items (src-tauri/src/menu.rs) arrive here by id. */
function onMenu(id: string) {
  if (id === 'new-session') {
    if (!app.panel) openPanel()
  } else if (id === 'add-project') void addProject()
  else if (id === 'close-session') void closeFocused()
  else if (id === 'split-right') void split('row')
  else if (id === 'split-down') void split('col')
  else if (id === 'toggle-panel') toggleSide()
  else if (id === 'review-changes') reviewChanges()
  else if (id === 'command-palette') app.palette = !app.palette
  else if (id === 'settings') app.settingsOpen = !app.settingsOpen
  else if (id === 'show-guide') {
    app.panel = null
    app.guide = true
  } else if (id === 'copy') void copySelection()
  else if (id === 'paste') void pasteClipboard()
  else if (id.startsWith('session-')) showIndex(Number(id.slice('session-'.length)))
}

onMounted(async () => {
  await load()
  await listen<string>('menu', (e) => onMenu(e.payload))
  await commands.menuReady()
  // One window-wide drop target, hit-tested: folders on the sidebar become projects,
  // anything on a pane is pasted as quoted paths into that pane's session.
  await getCurrentWebview().onDragDropEvent((e) => {
    if (e.payload.type !== 'drop' || !e.payload.paths.length) return
    const { x, y } = e.payload.position
    const el = document.elementFromPoint(x / devicePixelRatio, y / devicePixelRatio)
    if (el?.closest('[data-drop="sidebar"]')) {
      for (const p of e.payload.paths) void addProject(p)
      return
    }
    const pane = el?.closest('[data-pane-root]')?.getAttribute('data-pane-root')
    if (pane != null) pastePaths(Number(pane), e.payload.paths)
  })
})
</script>

<template>
  <div class="flex h-full">
    <ProjectSidebar />
    <main class="relative flex min-w-0 flex-1" :class="app.layout.dir === 'col' ? 'flex-col' : 'flex-row'">
      <SessionPane v-for="(_, i) in app.layout.panes" :key="i" :index="i" />
      <NewSession v-if="app.panel" />
      <StartGuide v-else-if="app.guide || !app.sessions.length" />
      <CommandPalette v-if="app.palette" @run="onMenu" />
      <SettingsPanel v-if="app.settingsOpen" />
    </main>
    <SidePanel v-if="app.layout.side.open" />
  </div>
</template>
