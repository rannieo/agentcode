import { test } from 'node:test'
import assert from 'node:assert/strict'
import { listMove, xtermHandlesKey } from './keys.ts'

type K = { key: string; ctrlKey?: boolean; altKey?: boolean; shiftKey?: boolean; metaKey?: boolean }
const code = (key: string) =>
  /^[a-z]$/i.test(key) ? `Key${key.toUpperCase()}` : /^\d$/.test(key) ? `Digit${key}` : key === '\\' ? 'Backslash' : key === ',' ? 'Comma' : key
const ev = (k: K) => ({ metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, code: code(k.key), ...k })

const mustPass: K[] = [
  { key: 'b', ctrlKey: true }, // background task
  { key: 'c', ctrlKey: true }, // interrupt
  { key: 'r', ctrlKey: true }, // history search
  { key: 'd', ctrlKey: true }, // EOF
  { key: 'w', ctrlKey: true }, // delete word
  { key: 't', ctrlKey: true },
  { key: 'z', ctrlKey: true },
  { key: 'Escape' }, // interrupt / Esc Esc rewind
  { key: 'Tab', shiftKey: true }, // mode cycle
  { key: 'Enter', altKey: true }, // newline in claude
  { key: 'Enter', shiftKey: true },
  { key: 'b', altKey: true }, // word back with Option-as-Meta
  { key: '!' },
  { key: '@', shiftKey: true },
]

test('native agent keybindings always reach the PTY', () => {
  for (const mac of [true, false])
    for (const k of mustPass) assert.equal(xtermHandlesKey(ev(k), mac), true, `${mac ? 'mac' : 'linux'} ${JSON.stringify(k)}`)
})

test('macOS: only Cmd shortcuts are claimed by the app', () => {
  for (const key of ['c', 'v', 'w', 't', 'k', '1', '\\', 'q'])
    assert.equal(xtermHandlesKey(ev({ key, metaKey: true }), true), false, `Cmd+${key}`)
})

test('Linux: only Ctrl+Shift app keys and Alt+digit are claimed', () => {
  for (const key of ['t', 'o', 'w', 'd', 'e', 'g', 'k', 'c', 'v', 'q', '\\', ','])
    assert.equal(xtermHandlesKey(ev({ key, ctrlKey: true, shiftKey: true }), false), false, `Ctrl+Shift+${key}`)
  for (const key of ['1', '5', '9']) assert.equal(xtermHandlesKey(ev({ key, altKey: true }), false), false, `Alt+${key}`)
  for (const k of [{ key: 'r', ctrlKey: true, shiftKey: true }, { key: '0', altKey: true }, { key: 't', metaKey: true }])
    assert.equal(xtermHandlesKey(ev(k), false), true, JSON.stringify(k))
})

test('Changes list: arrows clamp, Home/End jump, other keys ignored', () => {
  assert.equal(listMove('ArrowDown', 0, 3), 1)
  assert.equal(listMove('ArrowDown', 2, 3), 2)
  assert.equal(listMove('ArrowUp', 0, 3), 0)
  assert.equal(listMove('End', 0, 3), 2)
  assert.equal(listMove('Home', 2, 3), 0)
  assert.equal(listMove(' ', 1, 3), null)
  assert.equal(listMove('ArrowDown', 0, 0), null)
})
