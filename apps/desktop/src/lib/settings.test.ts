import { test } from 'node:test'
import assert from 'node:assert/strict'
import { defaultSettings, parseSettings } from './settings.ts'

test('settings: saved values load, bad or missing ones fall back to defaults', () => {
  assert.deepEqual(parseSettings(null), defaultSettings())
  assert.deepEqual(parseSettings('not json'), defaultSettings())
  assert.deepEqual(parseSettings('{"optionAsMeta":true,"defaultAgent":"codex","theme":"light"}'), {
    optionAsMeta: true,
    defaultAgent: 'codex',
    theme: 'light',
  })
  assert.deepEqual(parseSettings('{"optionAsMeta":"yes","defaultAgent":"toString","theme":"blue"}'), defaultSettings())
})
