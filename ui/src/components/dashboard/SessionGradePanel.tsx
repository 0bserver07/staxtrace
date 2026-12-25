import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'

import { getSessionGrade, gradeSession } from '../../services/api'
import { MARKS, markText, reason } from '../../services/grades'

/** The marks a local model gave a session, or a button to get some. */
export default function SessionGradePanel({
  sessionId,
  isGraded,
}: {
  sessionId: string
  isGraded: boolean
}) {
  const client = useQueryClient()
  const key = ['sessionGrade', sessionId]
  const stored = useQuery({
    queryKey: key,
    queryFn: () => getSessionGrade(sessionId),
    enabled: isGraded,
  })
  const grading = useMutation({
    mutationFn: () => gradeSession(sessionId),
    onSuccess: (grade) => {
      client.setQueryData(key, grade)
      void client.invalidateQueries({ queryKey: ['jsonlFiles'] })
    },
  })
  if (stored.isLoading) return null
  const grade = stored.data ?? null

  return (
    <div
      data-testid="session-grade"
      className="p-3 bg-gray-50/60 dark:bg-gray-900/60 border border-gray-200 dark:border-gray-800 rounded-lg text-xs space-y-2"
    >
      <div className="flex items-center gap-3 flex-wrap">
        <span className="text-gray-500">Quality</span>
        {grade && (
          <span className="text-gray-800 dark:text-gray-200 font-medium">
            {markText(grade.overall_score)} of 10
          </span>
        )}
        <span className="flex-1 text-gray-500">
          {grade
            ? `Graded by ${grade.grader_model}${grade.outdated ? ', but the session went on after that' : ''}`
            : 'Your local model in Ollama can grade how this session went.'}
        </span>
        <button
          type="button"
          onClick={() => grading.mutate()}
          disabled={grading.isPending}
          className="px-2.5 py-1 rounded border bg-white dark:bg-gray-800 border-gray-200 dark:border-gray-700 text-gray-700 dark:text-gray-300 hover:bg-gray-200 dark:hover:bg-gray-700 disabled:opacity-50"
        >
          {grading.isPending ? 'The model is reading…' : grade ? 'Grade again' : 'Grade it'}
        </button>
      </div>

      {grading.isError && <p className="text-red-500 dark:text-red-400">{reason(grading.error)}</p>}

      {grade && (
        <>
          <dl className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-3">
            {MARKS.map(({ name, label, note }) => (
              <div key={name} title={note}>
                <dt className="text-gray-500">{label}</dt>
                <dd className="text-gray-800 dark:text-gray-200 tabular-nums">
                  {markText(grade.grades[name])}
                </dd>
              </div>
            ))}
          </dl>
          {grade.rationale && <p className="text-gray-700 dark:text-gray-300">{grade.rationale}</p>}
          {grade.suggestions.length > 0 && (
            <ul className="list-disc pl-4 text-gray-600 dark:text-gray-400">
              {grade.suggestions.map((advice, nth) => (
                <li key={nth}>{advice}</li>
              ))}
            </ul>
          )}
        </>
      )}
    </div>
  )
}
