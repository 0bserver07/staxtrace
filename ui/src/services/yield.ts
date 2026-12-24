// What became of the commits of a session, in a few words for a table.

import type { YieldEntry } from '../types/api'

export interface Note {
  label: string
  color: 'green' | 'red' | 'yellow' | 'gray'
  /** The whole of it, for a tooltip. */
  title: string
}

const DAY_MS = 86_400_000

function days(iso: string, now: number): number {
  return Math.max(0, Math.floor((now - new Date(iso).getTime()) / DAY_MS))
}

/** The commits a session made, or had a part in. */
export function commitsNote(entry: YieldEntry): Note | null {
  const commits = entry.commits
  if (commits.length === 0) return null
  const lines = commits.map(
    c => `${c.commit_sha.slice(0, 8)} ${c.subject ?? ''} (${Math.round(c.confidence * 100)}% sure)`,
  )
  return { label: String(commits.length), color: 'gray', title: lines.join('\n') }
}

/** The pull request they came in with; the last one if there are several. */
export function pullRequestNote(entry: YieldEntry): Note | null {
  const pull = entry.pr[entry.pr.length - 1]
  if (!pull) return null
  const more = entry.pr.length > 1 ? ` +${entry.pr.length - 1}` : ''
  return {
    label: `#${pull.pr_number} ${pull.state}${more}`,
    color: pull.state === 'merged' ? 'green' : pull.state === 'closed' ? 'red' : 'yellow',
    title: entry.pr.map(p => `#${p.pr_number} ${p.state}: ${p.title ?? ''}`).join('\n'),
  }
}

/** How the checks of the last commit went that had any. */
export function checksNote(entry: YieldEntry): Note | null {
  const last = [...entry.commits]
    .reverse()
    .find(c => entry.ci_runs.some(run => run.commit_sha === c.commit_sha))
  if (!last) return null
  const runs = entry.ci_runs.filter(run => run.commit_sha === last.commit_sha)
  const title = runs.map(run => `${run.workflow_name ?? run.run_id}: ${run.status}`).join('\n')
  const failed = runs.filter(run => run.status === 'failure').length
  if (failed > 0) return { label: `${failed} failed`, color: 'red', title }
  if (runs.every(run => run.status === 'success')) return { label: 'passed', color: 'green', title }
  return { label: 'not done', color: 'yellow', title }
}

/** Whether the commits are still as they were made. */
export function holdsNote(entry: YieldEntry, now: number = Date.now()): Note | null {
  const commits = entry.commits
  const last = commits[commits.length - 1]
  if (!last) return null
  const back = commits.filter(c => c.reverted_by)
  if (back.length > 0) {
    const label = commits.length > 1 ? `${back.length} of ${commits.length} taken back` : 'taken back'
    return { label, color: 'red', title: back.map(c => c.subject ?? c.commit_sha).join('\n') }
  }
  const changed = commits.filter(c => c.later_commits > 0)
  if (changed.length > 0) {
    const title = changed.map(c => `${c.subject ?? c.commit_sha}: ${c.later_commits} later`)
    return {
      label: 'changed since',
      color: 'yellow',
      title: `Later commits changed the same files.\n${title.join('\n')}`,
    }
  }
  const age = days(last.committed_at, now)
  return {
    label: `${age}d`,
    color: 'green',
    title: `No commit has changed the same files in ${age} days (looked for up to 30).`,
  }
}
