import { test } from 'node:test'
import assert from 'node:assert/strict'
import { parsePatch, sideBySide } from './diff.ts'

const patch = `diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1,3 +1,4 @@
 one
-two
+2
+3
 four
\\ No newline at end of file
`

test('patch lines carry old and new line numbers', () => {
  const lines = parsePatch(patch)
  assert.deepEqual(
    lines.map((l) => (l.kind === 'hunk' ? 'hunk' : `${l.kind} ${l.old ?? '-'} ${l.new ?? '-'} ${l.text}`)),
    ['hunk', 'ctx 1 1 one', 'del 2 - two', 'add - 2 2', 'add - 3 3', 'ctx 3 4 four'],
  )
})

test('side by side pairs removals with additions', () => {
  const rows = sideBySide(parsePatch(patch))
  const show = (l?: { text: string }) => l?.text ?? '·'
  assert.deepEqual(
    rows.map((r) => ('hunk' in r ? 'hunk' : `${show(r.left)}|${show(r.right)}`)),
    ['hunk', 'one|one', 'two|2', '·|3', 'four|four'],
  )
})
