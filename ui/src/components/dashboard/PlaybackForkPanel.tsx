import { useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'

import { reason } from '../../services/grades'
import { ollamaApi } from '../../services/ollama'
import {
  forksAt,
  forkSession,
  getSessionForks,
  modelsHere,
  stepText,
} from '../../services/sessionForks'
import type { ForkAnswer } from '../../services/sessionForks'

function Answer({ who, answer, note }: { who: string; answer: ForkAnswer; note?: string }) {
  return (
    <div className="rounded border border-gray-200 dark:border-gray-800 p-3 space-y-2 min-w-0">
      <div className="font-medium text-gray-800 dark:text-gray-200">{who}</div>
      <div className="max-h-64 overflow-auto space-y-2">
        {answer.answer && (
          <p className="whitespace-pre-wrap break-words text-gray-700 dark:text-gray-300">
            {answer.answer}
          </p>
        )}
        {answer.calls.map((call, nth) => (
          <pre
            key={nth}
            className="whitespace-pre-wrap break-words font-mono text-gray-800 dark:text-gray-200"
          >
            {stepText(call)}
          </pre>
        ))}
      </div>
      {note && <p className="text-gray-500">{note}</p>}
    </div>
  )
}

/** Has another model answer in place of a step's reply, and shows both. */
export default function PlaybackForkPanel({
  sessionId,
  message,
}: {
  sessionId: string
  /** The number of the message that made the step. */
  message: number
}) {
  const client = useQueryClient()
  const [picked, setPicked] = useState('')
  const stop = useRef<AbortController | null>(null)
  const key = ['sessionForks', sessionId]
  const models = useQuery({
    queryKey: ['localModels'],
    queryFn: async () => modelsHere(await ollamaApi.listModels()),
    staleTime: 60_000,
  })
  const forks = useQuery({ queryKey: key, queryFn: () => getSessionForks(sessionId) })
  const asking = useMutation({
    mutationFn: (asked: { message: number; model: string }) => {
      stop.current = new AbortController()
      return forkSession(sessionId, asked.message, asked.model, stop.current.signal)
    },
    onSuccess: () => client.invalidateQueries({ queryKey: key }),
  })

  const names = models.data ?? []
  const model = names.includes(picked) ? picked : (names[0] ?? '')
  const here = forksAt(forks.data ?? [], message)
  const did = here[0]?.session_did
  const wasStopped = asking.error instanceof Error && asking.error.name === 'AbortError'

  return (
    <div
      data-testid="playback-forks"
      className="rounded-md border border-gray-200 dark:border-gray-800 p-3 text-xs space-y-3"
    >
      <div className="flex items-center gap-2 flex-wrap">
        <span className="flex-1 text-gray-500">
          What would another model have done here? It reads what came before and answers once.
          Nothing it asks for is run.
        </span>
        {names.length > 0 && (
          <>
            <select
              value={model}
              onChange={(e) => setPicked(e.target.value)}
              aria-label="Model to ask"
              className="rounded border border-gray-200 dark:border-gray-700 bg-white dark:bg-gray-800 px-2 py-1"
            >
              {names.map((name) => (
                <option key={name}>{name}</option>
              ))}
            </select>
            <button
              type="button"
              onClick={() =>
                asking.isPending ? stop.current?.abort() : asking.mutate({ message, model })
              }
              className="px-2.5 py-1 rounded border bg-white dark:bg-gray-800 border-gray-200 dark:border-gray-700 text-gray-700 dark:text-gray-300 hover:bg-gray-200 dark:hover:bg-gray-700"
            >
              {asking.isPending ? 'Stop' : 'Fork from here'}
            </button>
          </>
        )}
      </div>

      {models.isSuccess && names.length === 0 && (
        <p className="text-gray-500">
          This needs Ollama, with a model that runs on this computer.
        </p>
      )}
      {asking.isPending && (
        <p className="text-gray-500">
          {asking.variables.model} is reading the session. That can take minutes.
        </p>
      )}
      {asking.isError && !wasStopped && asking.variables.message === message && (
        <p className="text-red-500 dark:text-red-400">{reason(asking.error)}</p>
      )}
      {forks.isError && (
        <p className="text-red-500 dark:text-red-400">{reason(forks.error)}</p>
      )}

      {did && (
        <div className="grid grid-cols-1 xl:grid-cols-2 gap-3">
          <Answer who={`This session${did.model ? `, ${did.model}` : ''}`} answer={did} />
          {here.map((fork) => (
            <Answer
              key={fork.id}
              who={fork.model ?? ''}
              answer={fork}
              note={[
                fork.reason,
                fork.cut && 'It had no room to finish.',
                fork.shortened > 0 && `${fork.shortened} earlier steps were shortened to fit.`,
              ]
                .filter(Boolean)
                .join(' ')}
            />
          ))}
        </div>
      )}
    </div>
  )
}
