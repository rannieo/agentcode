// Shiki, loaded the first time a diff is shown (perf rule 8). JavaScript regex engine: no
// WebAssembly, so the CSP stays as it is. Grammars are bundled chunks, never fetched.
import type { HighlighterGeneric, ThemedToken } from 'shiki'

export type { ThemedToken }
const THEME = 'github-dark-default'
// Note: whole-diff highlighting gets slow past this; plain text beyond it.
const MAX_LINES = 4000
// eslint-disable-next-line @typescript-eslint/no-explicit-any
let shiki: Promise<HighlighterGeneric<any, any>> | undefined

async function highlighter() {
  shiki ??= (async () => {
    const [{ createHighlighter }, { createJavaScriptRegexEngine }] = await Promise.all([
      import('shiki'),
      import('shiki/engine/javascript'),
    ])
    return createHighlighter({ themes: [THEME], langs: [], engine: createJavaScriptRegexEngine({ forgiving: true }) })
  })()
  return shiki
}

/** Tokens per line, or null for unknown languages and huge diffs. */
export async function tokenize(path: string, lines: string[]): Promise<ThemedToken[][] | null> {
  if (!lines.length || lines.length > MAX_LINES) return null
  const { bundledLanguagesInfo } = await import('shiki')
  const name = (path.split('/').pop() ?? '').toLowerCase()
  const ext = name.includes('.') ? name.split('.').pop()! : name
  const lang = bundledLanguagesInfo.find((l) => l.id === ext || l.aliases?.includes(ext) || l.aliases?.includes(name))?.id
  if (!lang) return null
  const h = await highlighter()
  await h.loadLanguage(lang)
  // One block, so multi-line strings and comments color right across neighboring lines.
  return h.codeToTokensBase(lines.join('\n'), { lang, theme: THEME })
}
