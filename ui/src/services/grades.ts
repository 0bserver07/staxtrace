// The marks a local model gives a session, from 1 to 10.

export interface SessionGrade {
  session_id: string
  overall_score: number
  /** By the names in MARKS. Null where the model couldn't tell. */
  grades: Record<string, number | null>
  rationale: string
  suggestions: string[]
  graded_at: string
  grader_model: string
  /** The session went on after it was graded. */
  outdated: boolean
}

/** What is graded, in the order it is shown. */
export const MARKS: { name: string; label: string; note?: string }[] = [
  { name: 'success', label: 'Done and working' },
  { name: 'execution_efficiency', label: 'Direct way there' },
  { name: 'tests', label: 'Tested' },
  { name: 'code_quality', label: 'Clear code' },
  { name: 'edge_cases', label: 'Edge cases' },
  {
    name: 'goal_clarity',
    label: 'Clear request',
    note: 'Says how clear the prompts were, so it is not in the overall mark',
  },
]

/** `8`, `7.5`, or a dash. */
export function markText(mark: number | null | undefined): string {
  return mark == null ? '–' : String(Math.round(mark * 10) / 10)
}

/** The best first, those without a mark last. */
export function byGrade(
  a: { grade?: number | null; modified: number },
  b: { grade?: number | null; modified: number },
): number {
  return (b.grade ?? 0) - (a.grade ?? 0) || b.modified - a.modified
}

/** What the server says went wrong, out of the message of a failed request. */
export function reason(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error)
  const body = message.slice(message.indexOf('{'))
  try {
    const { detail } = JSON.parse(body) as { detail?: unknown }
    if (typeof detail === 'string' && detail) return detail
  } catch {
    // Not from the server, for example when it can't be reached.
  }
  return message
}
