import assert from 'node:assert/strict'
import { test } from 'node:test'

import { checksNote, commitsNote, holdsNote, pullRequestNote } from '../../src/services/yield.ts'
import type { LinkedCommit, YieldEntry } from '../../src/types/api.ts'

const NOW = Date.parse('2026-12-20T12:00:00Z')

function commit(sha: string, more: Partial<LinkedCommit> = {}): LinkedCommit {
  return {
    commit_sha: sha.repeat(40),
    repo_slug: 'me/shop',
    committed_at: '2026-12-10T10:00:00+00:00',
    subject: `fix: ${sha}`,
    files: 1,
    link_type: 'authored',
    confidence: 0.95,
    pr_number: null,
    later_commits: 0,
    last_later_at: null,
    reverted_by: null,
    reverted_at: null,
    ...more,
  }
}

function entry(more: Partial<YieldEntry>): YieldEntry {
  return {
    session_id: 's',
    project_slug: 'p',
    cwd: '/shop',
    started_at: '2026-12-10T09:00:00Z',
    cost_usd: 1,
    classification: 'productive',
    follow_commit_sha: null,
    follow_commit_msg: null,
    follow_commit_age_hours: null,
    pr: [],
    ci_runs: [],
    commits: [],
    ...more,
  }
}

test('a session without commits has nothing to say', () => {
  const none = entry({})
  for (const note of [commitsNote, pullRequestNote, checksNote]) assert.equal(note(none), null)
  assert.equal(holdsNote(none, NOW), null)
})

test('commits are counted and named', () => {
  const note = commitsNote(entry({ commits: [commit('a'), commit('b')] }))
  assert.equal(note?.label, '2')
  assert.equal(note?.title, 'aaaaaaaa fix: a (95% sure)\nbbbbbbbb fix: b (95% sure)')
})

test('of several pull requests the last one is shown', () => {
  const pull = (pr_number: number, state: string) => ({
    provider: 'github',
    repo_slug: 'me/shop',
    pr_number,
    title: 'Totals',
    state,
    merged_at: null,
    reverted_at: null,
    author: null,
  })
  const note = pullRequestNote(entry({ pr: [pull(6, 'closed'), pull(7, 'merged')] }))
  assert.equal(note?.label, '#7 merged +1')
  assert.equal(note?.color, 'green')
})

test('the checks are those of the last commit that had any', () => {
  const run = (sha: string, status: string) => ({
    provider: 'github',
    repo_slug: 'me/shop',
    run_id: `${sha}-${status}`,
    commit_sha: sha.repeat(40),
    status,
    workflow_name: 'tests',
    started_ts: null,
    completed_ts: null,
  })
  const commits = [commit('a'), commit('b'), commit('c')]
  const first = run('a', 'failure')
  assert.equal(checksNote(entry({ commits, ci_runs: [first] }))?.label, '1 failed')
  assert.equal(checksNote(entry({ commits, ci_runs: [first, run('b', 'success')] }))?.label, 'passed')
  assert.equal(checksNote(entry({ commits, ci_runs: [first, run('c', 'queued')] }))?.label, 'not done')
})

test('what was taken back comes before what was changed, and that before the days', () => {
  const back = commit('a', { reverted_by: 'x' })
  const changed = commit('b', { later_commits: 2 })
  assert.equal(holdsNote(entry({ commits: [back] }), NOW)?.label, 'taken back')
  assert.equal(holdsNote(entry({ commits: [back, changed] }), NOW)?.label, '1 of 2 taken back')
  assert.equal(holdsNote(entry({ commits: [changed, commit('c')] }), NOW)?.label, 'changed since')
  assert.equal(holdsNote(entry({ commits: [commit('c')] }), NOW)?.label, '10d')
})
