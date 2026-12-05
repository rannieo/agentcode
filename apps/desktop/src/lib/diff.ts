/** One line of a unified patch. `i` numbers code lines (not hunk headers) for highlighting. */
export type Line =
  | { kind: 'hunk'; text: string }
  | { kind: 'add' | 'del' | 'ctx'; text: string; i: number; old?: number; new?: number }
export type CodeLine = Exclude<Line, { kind: 'hunk' }>
/** Side by side: removed lines on the left, added on the right, context on both. */
export type Row = { hunk: string } | { left?: CodeLine; right?: CodeLine }

export function parsePatch(patch: string): Line[] {
  const out: Line[] = []
  let oldNo = 0
  let newNo = 0
  let i = 0
  let inHunk = false
  for (const raw of patch.split('\n')) {
    const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw)
    if (m) {
      oldNo = Number(m[1])
      newNo = Number(m[2])
      inHunk = true
      out.push({ kind: 'hunk', text: raw })
      continue
    }
    if (!inHunk) continue // file header
    const text = raw.slice(1)
    if (raw[0] === '+') out.push({ kind: 'add', text, i: i++, new: newNo++ })
    else if (raw[0] === '-') out.push({ kind: 'del', text, i: i++, old: oldNo++ })
    else if (raw[0] === ' ') out.push({ kind: 'ctx', text, i: i++, old: oldNo++, new: newNo++ })
    // "\ No newline at end of file" and the final empty string carry no code.
  }
  return out
}

export function sideBySide(lines: Line[]): Row[] {
  const rows: Row[] = []
  let dels: CodeLine[] = []
  let adds: CodeLine[] = []
  const flush = () => {
    for (let k = 0; k < Math.max(dels.length, adds.length); k++) rows.push({ left: dels[k], right: adds[k] })
    dels = []
    adds = []
  }
  for (const l of lines) {
    if (l.kind === 'del') {
      if (adds.length) flush()
      dels.push(l)
    } else if (l.kind === 'add') adds.push(l)
    else {
      flush()
      rows.push(l.kind === 'hunk' ? { hunk: l.text } : { left: l, right: l })
    }
  }
  flush()
  return rows
}
