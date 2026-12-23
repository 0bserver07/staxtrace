import test from 'node:test'
import assert from 'node:assert/strict'

import { countTurns } from '../../src/services/transcript.ts'

const user = (content: unknown) => ({ type: 'user', message: { role: 'user', content } })
const reply = (id: string, content: unknown) => ({ type: 'assistant', message: { role: 'assistant', id, content } })

test('a tool result is no prompt and a reply counts once', () => {
  const lines = [
    { type: 'file-history-snapshot' },
    user('fix the total'),
    reply('m1', [{ type: 'text', text: 'Looking.' }]),
    reply('m1', [{ type: 'tool_use', id: 't1', name: 'Read', input: {} }]),
    user([{ type: 'tool_result', tool_use_id: 't1', content: 'def total' }]),
    reply('m2', [{ type: 'text', text: 'Done.' }]),
    user([{ type: 'text', text: 'and test it' }]),
    user('[Request interrupted by user]'),
  ]
  assert.deepEqual(countTurns(lines), { prompts: 2, replies: 2 })
})

test('replies without an id count one by one', () => {
  const said = { type: 'assistant', message: { role: 'assistant', content: 'ok' } }
  assert.deepEqual(countTurns([said, said]), { prompts: 0, replies: 2 })
})
