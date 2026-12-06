import { test } from 'node:test'
import assert from 'node:assert/strict'
import { actions, matches } from './palette.ts'

test('palette filter: every word must match, in any order, any case', () => {
  assert.equal(matches('', 'Split Right'), true)
  assert.equal(matches('split', 'Split Right'), true)
  assert.equal(matches('right split', 'Split Right'), true)
  assert.equal(matches('fix   api', 'fix login · api ⎇ fix/login'), true)
  assert.equal(matches('split up', 'Split Right'), false)
})

test('palette actions carry the platform shortcut', () => {
  const mac = actions(true).find((a) => a.id === 'split-down')!
  const linux = actions(false).find((a) => a.id === 'split-down')!
  assert.equal(mac.key, '⇧⌘D')
  assert.equal(linux.key, 'Ctrl+Shift+E')
  assert.equal(actions(false).find((a) => a.id === 'new-session')!.key, 'Ctrl+Shift+T')
})
