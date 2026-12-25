import { test } from 'node:test'
import assert from 'node:assert/strict'

import { byGrade, markText, reason } from '../../src/services/grades.ts'

test('a mark has at most one decimal, and none is a dash', () => {
  assert.equal(markText(8), '8')
  assert.equal(markText(7.25), '7.3')
  assert.equal(markText(null), '–')
  assert.equal(markText(undefined), '–')
})

test('the best sessions come first, those without a mark last', () => {
  const sessions = [
    { id: 'none-old', modified: 1 },
    { id: 'six', grade: 6, modified: 2 },
    { id: 'none-new', grade: null, modified: 9 },
    { id: 'nine-old', grade: 9, modified: 3 },
    { id: 'nine-new', grade: 9, modified: 4 },
  ]
  assert.deepEqual(
    [...sessions].sort(byGrade).map((session) => session.id),
    ['nine-new', 'nine-old', 'six', 'none-new', 'none-old'],
  )
})

test('the reason is what the server says, else the message', () => {
  const failed = new Error('503 Service Unavailable: {"detail":"Is Ollama running?"}')
  assert.equal(reason(failed), 'Is Ollama running?')
  assert.equal(reason(new Error('Failed to fetch')), 'Failed to fetch')
  assert.equal(reason(new Error('500 Oops: {"detail":3}')), '500 Oops: {"detail":3}')
})
