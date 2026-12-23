import { formatModelName } from '../../services/format'

// One prompt with everything done for it: GET /api/interaction/{id}.

/** One message of an interaction. */
export interface InteractionRecord {
  session_id: string
  kind: string
  timestamp: string
  model: string | null
  content: string
  tokens: Record<string, number>
  tools: unknown[]
  is_error: boolean
  message_id: string
  uuid: string
}

export interface InteractionResponse {
  interaction_id: string
  session_id: string
  start_time: string
  end_time: string
  model: string | null
  tool_count: number
  assistant_steps: number
  tools_used: unknown[]
  command: InteractionRecord
  responses: InteractionRecord[]
  tool_results: InteractionRecord[]
}

export async function fetchInteraction(id: string): Promise<InteractionResponse> {
  const res = await fetch(`/api/interaction/${encodeURIComponent(id)}`)
  if (!res.ok) {
    const text = await res.text().catch(() => '')
    throw new Error(`${res.status} ${res.statusText}${text ? `: ${text}` : ''}`)
  }
  return res.json()
}

export function formatTimestamp(ts: string): string {
  const d = new Date(ts)
  if (Number.isNaN(d.getTime())) return ts
  return d.toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  })
}

export function truncateSessionId(id: string): string {
  if (id.length <= 12) return id
  return id.slice(0, 8) + '...'
}

const SEPARATOR = '\n\n— —\n\n'

/** The texts of some messages; a message that only calls tools has none. */
function texts(records: InteractionRecord[]): string {
  return records.map((r) => r.content).filter((text) => text.trim()).join(SEPARATOR)
}

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? '' : 's'}`
}

export default function InteractionView({ ix }: { ix: InteractionResponse }) {
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-2 flex-wrap text-[10px] text-gray-600 dark:text-gray-400">
        <span className="font-mono" title={ix.session_id}>session {truncateSessionId(ix.session_id)}</span>
        <span>•</span>
        <span>{formatTimestamp(ix.start_time)}</span>
        <span>•</span>
        <span>{plural(ix.assistant_steps, 'step')}</span>
        <span>•</span>
        <span>{plural(ix.tool_count, 'tool')}</span>
        {ix.model && (
          <>
            <span>•</span>
            <span title={ix.model}>{formatModelName(ix.model)}</span>
          </>
        )}
      </div>

      <div className="border-l-2 border-indigo-700 pl-2">
        <div className="text-[10px] uppercase tracking-wider text-indigo-700 dark:text-indigo-300 mb-0.5">prompt</div>
        <pre className="text-gray-700 dark:text-gray-300 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed max-h-60 overflow-y-auto">
          {ix.command.content}
        </pre>
      </div>

      {ix.responses.length > 0 && (
        <div className="border-l-2 border-green-800 pl-2">
          <div className="text-[10px] uppercase tracking-wider text-green-700 dark:text-green-300 mb-0.5">
            replies ({ix.assistant_steps})
          </div>
          <pre className="text-gray-700 dark:text-gray-300 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed max-h-60 overflow-y-auto">
            {texts(ix.responses)}
          </pre>
        </div>
      )}

      {ix.tool_results.length > 0 && (
        <div className="border-l-2 border-yellow-800 pl-2">
          <div className="text-[10px] uppercase tracking-wider text-yellow-700 dark:text-yellow-300 mb-0.5">
            tool results ({ix.tool_results.length})
          </div>
          <pre className="text-gray-600 dark:text-gray-400 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed max-h-40 overflow-y-auto">
            {texts(ix.tool_results)}
          </pre>
        </div>
      )}
    </div>
  )
}
