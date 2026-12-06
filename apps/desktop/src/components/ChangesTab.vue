<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, useTemplateRef, watch } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { commands, type BranchState_Serialize as BranchState, type FileChange_Serialize as FileChange } from '../bindings.ts'
import { app, focusPane, serial, type Session } from '../lib/app.ts'
import { listMove } from '../lib/keys.ts'
import { parsePatch, sideBySide, type Line } from '../lib/diff.ts'
import { tokenize, type ThemedToken } from '../lib/highlight.ts'

// Worktree session: everything since its base commit. Current checkout: uncommitted.
const props = defineProps<{ session: Session }>()
const id = props.session.id
// Note: past this many lines a diff waits for a click; virtualize if that gets in the way.
const COLLAPSE = 1500

const files = shallowRef<FileChange[]>([])
const error = ref('')
const selected = ref<string | null>(null)
const lines = shallowRef<Line[]>([])
const tokens = shallowRef<ThemedToken[][] | null>(null)
const diffError = ref('')
const split = ref(false)
const expanded = ref(false)

// Git actions: commit the checked files, push, open the PR (only git/gh/browser go online).
const unchecked = ref(new Set<string>())
const message = ref('')
const branch = ref<BranchState | null>(null)
const busy = ref('')
const gitError = ref('')
const prOpened = ref(opened.has(id))

const file = computed(() => files.value.find((f) => f.path === selected.value))
const checked = computed(() => files.value.filter((f) => f.dirty && !unchecked.value.has(f.path)))
const canPush = computed(() => !!branch.value?.branch && !!branch.value.remote && (!branch.value.upstream || branch.value.ahead > 0))
const canPr = computed(() => !!branch.value?.branch && !!branch.value.remote)
const rows = computed(() => (split.value ? sideBySide(lines.value) : []))
const collapsed = computed(() => lines.value.length > COLLAPSE && !expanded.value)

// A refresh can land while an older one is still loading; only the newest one applies.
let seq = 0
async function loadFiles() {
  const mine = ++seq
  try {
    const list = await commands.diffFiles(id)
    if (mine !== seq) return
    files.value = list
    error.value = ''
    branch.value = await commands.gitState(id).catch(() => null)
  } catch (e) {
    if (mine !== seq) return
    files.value = []
    error.value = String(e)
  }
  if (!files.value.some((f) => f.path === selected.value)) selected.value = files.value[0]?.path ?? null
  void claimFocus()
  await loadDiff(mine)
}

// Keyboard review (⌘G): the file list is one tab stop; arrows move the selection.
const list = useTemplateRef<HTMLElement>('list')
const diffBox = useTemplateRef<HTMLElement>('diffBox')

/** Take a pending ⌘G (or post-commit) focus request: the list, or the terminal when there's no list. */
async function claimFocus() {
  if (!app.review) return
  app.review = false
  await nextTick()
  if (list.value) list.value.focus()
  else void focusPane(app.layout.focus)
}

function onListKey(e: KeyboardEvent) {
  const i = files.value.findIndex((f) => f.path === selected.value)
  const to = listMove(e.key, i, files.value.length)
  const f = file.value
  if (to !== null) {
    if (to !== i) choose(files.value[to]!.path)
    void nextTick(() => list.value?.children[to]?.scrollIntoView({ block: 'nearest' }))
  } else if (e.key === ' ' && f?.dirty) toggle(f.path)
  else if ((e.key === 'PageDown' || e.key === 'PageUp') && diffBox.value) {
    const box = diffBox.value
    box.scrollBy({ top: (e.key === 'PageDown' ? 1 : -1) * box.clientHeight * 0.9 })
  } else if (e.key === 'Enter' && collapsed.value) expanded.value = true
  else return
  e.preventDefault()
}

async function loadDiff(mine = seq) {
  const f = file.value
  diffError.value = ''
  if (!f || f.added === null) {
    lines.value = []
    tokens.value = null
    return
  }
  try {
    const parsed = parsePatch(await commands.diffFile(id, f.path, f.status === '?'))
    if (mine !== seq) return
    lines.value = parsed
    tokens.value = null
    const code = parsed.flatMap((l) => (l.kind === 'hunk' ? [] : [l.text]))
    const t = await tokenize(f.path, code).catch(() => null)
    if (mine === seq) tokens.value = t
  } catch (e) {
    if (mine === seq) diffError.value = String(e)
  }
}

function toggle(path: string) {
  const next = new Set(unchecked.value)
  if (!next.delete(path)) next.add(path)
  unchecked.value = next
}

async function act(what: string, run: () => Promise<unknown>) {
  if (busy.value) return
  busy.value = what
  gitError.value = ''
  try {
    await run()
    return true
  } catch (e) {
    gitError.value = String(e)
  } finally {
    busy.value = ''
    void loadFiles()
  }
}

async function commit() {
  if (!message.value.trim() || !checked.value.length) return
  const ok = await act('commit', () => commands.gitCommit(id, checked.value.map((f) => f.path), message.value))
  // Unchecked files stay unchecked: the user left them out on purpose. Focus goes back to the
  // list (or the terminal if nothing is left); on failure it stays here with the error.
  if (ok) {
    message.value = ''
    await loadFiles()
    const next = files.value.find((f) => f.dirty)
    if (next) choose(next.path)
    app.review = true
  }
}

async function openPr() {
  if (await act('pr', () => commands.gitOpenPr(id))) {
    opened.add(id)
    prOpened.value = true
  }
}

function choose(path: string) {
  selected.value = path
  expanded.value = false
  void loadDiff(++seq)
}

let unlisten: (() => void) | undefined
onMounted(async () => {
  unlisten = await listen<number>('diff-changed', ({ payload }) => payload === id && void loadFiles())
  void loadFiles()
  void serial(() => commands.diffWatch(id, true)).catch((e) => (error.value = String(e)))
})
onUnmounted(() => {
  unlisten?.()
  void serial(() => commands.diffWatch(id, false))
})
// ⌘G while this tab is already showing.
watch(
  () => app.review,
  (r) => r && void claimFocus(),
)
// A finished turn is a natural moment to look again (FSEvents already covers edits).
watch(
  () => app.activity[id],
  (a) => a === 'done' && void loadFiles(),
)

const statusColor: Record<string, string> = { A: 'text-green-400', '?': 'text-green-400', D: 'text-red-400' }
const dir = (p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/') + 1) : '')
const base = (p: string) => p.slice(p.lastIndexOf('/') + 1)
const lineBg = { add: 'bg-green-500/10', del: 'bg-red-500/10', ctx: '' } as const
</script>

<script lang="ts">
// Sessions whose PR was opened this run: the button then reads "View PR".
const opened = new Set<number>()
</script>

<template>
  <p v-if="error" class="p-3 break-words text-zinc-500">{{ error }}</p>
  <p v-else-if="!files.length" class="flex-1 p-3 text-zinc-500">No changes.</p>
  <div v-else class="flex min-h-0 flex-1 flex-col">
    <ul
      ref="list"
      role="listbox"
      aria-label="Changed files"
      :aria-activedescendant="selected ? `file-${id}-${files.findIndex((f) => f.path === selected)}` : undefined"
      tabindex="0"
      class="group max-h-[35%] shrink-0 overflow-y-auto border-b border-zinc-800 py-1 outline-none"
      @keydown="onListKey"
    >
      <li
        v-for="(f, n) in files"
        :id="`file-${id}-${n}`"
        :key="f.path"
        role="option"
        :aria-selected="f.path === selected"
        class="flex cursor-default items-baseline gap-2 px-2 py-0.5"
        :class="f.path === selected ? 'bg-zinc-800 text-zinc-100 group-focus:ring-1 group-focus:ring-zinc-500 group-focus:ring-inset' : 'hover:bg-zinc-900'"
        :title="f.path"
        @mousedown.prevent
        @click="choose(f.path)"
      >
        <input
          v-if="f.dirty"
          type="checkbox"
          class="shrink-0 accent-zinc-400"
          tabindex="-1"
          :checked="!unchecked.has(f.path)"
          :aria-label="`Include ${f.path} in the commit`"
          @click.stop="toggle(f.path)"
        />
        <span v-else class="w-[13px] shrink-0" title="Already committed on this branch"></span>
        <span class="w-3 shrink-0 text-center font-mono" :class="statusColor[f.status] ?? 'text-amber-300'">{{ f.status === '?' ? 'A' : f.status }}</span>
        <span class="min-w-0 flex-1 truncate"><span class="text-zinc-500">{{ dir(f.path) }}</span>{{ base(f.path) }}</span>
        <span v-if="f.added === null" class="shrink-0 text-zinc-500">binary</span>
        <span v-else class="shrink-0 font-mono">
          <span class="text-green-400">+{{ f.added }}</span> <span class="text-red-400">−{{ f.removed }}</span>
        </span>
      </li>
    </ul>

    <div class="flex shrink-0 items-center gap-2 px-2 py-1 text-zinc-500">
      <span class="min-w-0 flex-1 truncate">{{ file?.path }}</span>
      <button class="rounded px-1.5 hover:text-zinc-300" tabindex="-1" @mousedown.prevent @click="split = !split">{{ split ? 'Unified' : 'Split' }}</button>
    </div>

    <div ref="diffBox" class="min-h-0 flex-1 overflow-auto font-mono text-[12px] leading-[18px]">
      <p v-if="diffError" class="p-3 font-sans break-words text-red-400">{{ diffError }}</p>
      <p v-else-if="file?.added === null" class="p-3 font-sans text-zinc-500">Binary file, not shown.</p>
      <button v-else-if="collapsed" class="m-3 rounded bg-zinc-800 px-2 py-1 font-sans hover:bg-zinc-700" @click="expanded = true">
        Show {{ lines.length }} lines
      </button>

      <div v-else-if="!split" class="min-w-max">
        <template v-for="(l, k) in lines" :key="k">
          <div v-if="l.kind === 'hunk'" class="bg-zinc-900 px-2 text-zinc-500">{{ l.text }}</div>
          <div v-else class="flex" :class="lineBg[l.kind]">
            <span class="w-10 shrink-0 pr-1 text-right text-zinc-600 select-none">{{ l.old ?? '' }}</span>
            <span class="w-10 shrink-0 pr-1 text-right text-zinc-600 select-none">{{ l.new ?? '' }}</span>
            <span class="w-4 shrink-0 text-center text-zinc-500 select-none">{{ l.kind === 'add' ? '+' : l.kind === 'del' ? '−' : '' }}</span>
            <span class="pr-4 whitespace-pre"
              ><template v-if="tokens?.[l.i]"><span v-for="(t, n) in tokens[l.i]" :key="n" :style="{ color: t.color }">{{ t.content }}</span></template
              ><template v-else>{{ l.text }}</template></span
            >
          </div>
        </template>
      </div>

      <div v-else class="grid min-w-max grid-cols-2">
        <template v-for="(r, k) in rows" :key="k">
          <div v-if="'hunk' in r" class="col-span-2 bg-zinc-900 px-2 text-zinc-500">{{ r.hunk }}</div>
          <template v-else>
            <div v-for="(l, side) in [r.left, r.right]" :key="side" class="flex" :class="l && l.kind !== 'ctx' ? lineBg[l.kind] : ''">
              <template v-if="l">
                <span class="w-10 shrink-0 pr-1 text-right text-zinc-600 select-none">{{ side === 0 ? l.old : l.new }}</span>
                <span class="pr-4 whitespace-pre"
                  ><template v-if="tokens?.[l.i]"><span v-for="(t, n) in tokens[l.i]" :key="n" :style="{ color: t.color }">{{ t.content }}</span></template
                  ><template v-else>{{ l.text }}</template></span
                >
              </template>
            </div>
          </template>
        </template>
      </div>
    </div>
  </div>

  <div v-if="!error && branch?.branch" class="shrink-0 border-t border-zinc-800 p-2">
    <template v-if="files.some((f) => f.dirty)">
      <textarea
        v-model="message"
        rows="2"
        placeholder="Commit message"
        aria-label="Commit message"
        class="block w-full resize-none rounded border border-zinc-700 bg-zinc-950 px-2 py-1 font-sans text-zinc-200 placeholder:text-zinc-600 focus:border-zinc-500 focus:outline-none"
        @keydown.meta.enter.prevent="commit"
        @keydown.ctrl.enter.prevent="commit"
      ></textarea>
    </template>
    <div class="mt-1.5 flex items-center gap-1.5">
      <button
        v-if="files.some((f) => f.dirty)"
        class="rounded bg-zinc-200 px-2 py-0.5 font-medium text-zinc-900 hover:bg-white disabled:opacity-40"
        :disabled="!!busy || !message.trim() || !checked.length"
        @click="commit"
      >
        {{ busy === 'commit' ? 'Committing…' : `Commit ${checked.length} file${checked.length === 1 ? '' : 's'}` }}
      </button>
      <span class="flex-1"></span>
      <button
        v-if="canPush"
        class="rounded bg-zinc-800 px-2 py-0.5 hover:bg-zinc-700 disabled:opacity-40"
        :disabled="!!busy"
        :title="branch.upstream ? `Push to ${branch.upstream}` : `Push ${branch.branch} to ${branch.remote}`"
        @click="act('push', () => commands.gitPush(id))"
      >
        {{ busy === 'push' ? 'Pushing…' : branch.upstream ? `Push ↑${branch.ahead}` : 'Publish branch' }}
      </button>
      <button
        v-if="canPr"
        class="rounded bg-zinc-800 px-2 py-0.5 hover:bg-zinc-700 disabled:opacity-40"
        :disabled="!!busy"
        @click="openPr"
      >
        {{ busy === 'pr' ? 'Opening…' : prOpened ? 'View PR' : 'Open PR' }}
      </button>
    </div>
    <p v-if="gitError" class="mt-1.5 max-h-32 overflow-y-auto font-mono text-[11px] break-words whitespace-pre-wrap text-red-400">{{ gitError }}</p>
  </div>
</template>
