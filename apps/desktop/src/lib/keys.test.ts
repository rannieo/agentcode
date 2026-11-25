import { test } from 'node:test'
import assert from 'node:assert/strict'
import { xtermHandlesKey } from './keys.ts'

type K = { key: string; ctrlKey?: boolean; altKey?: boolean; shiftKey?: boolean; metaKey?: boolean }
const ev = (k: K) => ({ metaKey: false, ...k })

test('native agent keybindings always reach the PTY', () => {
  const mustPass: K[] = [
    { key: 'b', ctrlKey: true }, // background task
    { key: 'c', ctrlKey: true }, // interrupt
    { key: 'r', ctrlKey: true }, // history search
    { key: 'd', ctrlKey: true },
    { key: 'z', ctrlKey: true },
    { key: 'Escape' }, // interrupt / Esc Esc rewind
    { key: 'Tab', shiftKey: true }, // mode cycle
    { key: 'Enter', altKey: true }, // newline in claude
    { key: 'Enter', shiftKey: true },
    { key: 'b', altKey: true }, // word back with Option-as-Meta
    { key: '!' },
    { key: '@', shiftKey: true },
  ]
  for (const k of mustPass) assert.equal(xtermHandlesKey(ev(k)), true, JSON.stringify(k))
})

test('only Cmd shortcuts are claimed by the app', () => {
  for (const key of ['c', 'v', 'w', 't', 'k', '1', '\\', 'q'])
    assert.equal(xtermHandlesKey(ev({ key, metaKey: true })), false, `Cmd+${key}`)
})
