import { test } from 'node:test'
import assert from 'node:assert/strict'

import { forksAt, modelsHere, stepText } from '../../src/services/sessionForks.ts'
import type { SessionFork } from '../../src/services/sessionForks.ts'

test('a fork belongs to every step of the reply it stands in for', () => {
  const at = (id: number, first: number, last: number) =>
    ({ id, session_did: { first_message: first, last_message: last } }) as SessionFork
  const forks = [at(1, 5, 9), at(2, 5, 9), at(3, 12, 12), { id: 4, session_did: null } as SessionFork]
  const ids = (message: number) => forksAt(forks, message).map((fork) => fork.id)
  assert.deepEqual(ids(5), [1, 2])
  assert.deepEqual(ids(9), [1, 2])
  assert.deepEqual(ids(10), [])
  assert.deepEqual(ids(12), [3])
})

test('only models that run here are offered', () => {
  const model = (name: string, more = {}) => ({ name, modified_at: '', size: 0, ...more })
  assert.deepEqual(
    modelsHere([
      model('qwen3:8b'),
      model('big:cloud'),
      model('big:120b-cloud'),
      model('named', { remote_host: 'https://ollama.com:443' }),
      model('nomic-embed-text'),
      model('reads', { capabilities: ['embedding'] }),
      model('talks', { capabilities: ['completion', 'tools'] }),
    ]),
    ['qwen3:8b', 'talks'],
  )
})

test('a step is its command, or the tool with what it was given', () => {
  const step = (name: string, input: unknown) => stepText({ name, summary: '', input })
  assert.equal(step('Bash', { command: 'pytest -q', timeout: 5 }), '$ pytest -q')
  assert.equal(step('Read', { file_path: 'a.py', limit: 5 }), 'Read\n  file_path: a.py\n  limit: 5')
  assert.equal(step('List', null), 'List')
})
