import { useState, useMemo, useEffect, useRef, useCallback } from 'react'
import { useQuery, keepPreviousData } from '@tanstack/react-query'
import { IconLoader2, IconX, IconChevronLeft, IconChevronRight } from '@tabler/icons-react'
import type { Message } from '../../types/api'
import type { Column } from '../common/DataTable'
import DataTable from '../common/DataTable'
import Badge from '../common/Badge'
import Modal from '../common/Modal'
import Markdown from '../common/Markdown'
import InteractionView, {
  fetchInteraction,
  formatTimestamp,
  truncateSessionId,
  type InteractionResponse,
} from '../common/InteractionView'
import ProviderChip from '../common/ProviderChip'
import { getMessages } from '../../services/api'
import { useFilters } from '../../services/filters'
import { getParam, NAV_EVENT, type NavDetail } from '../../services/navigation'
import { formatModelName } from '../../services/format'
import { csvField } from '../../services/csv'

interface MessagesTabProps {
  projectName: string
  /** The agents that worked in the project. */
  providers: string[]
}

const TYPE_COLORS: Record<string, 'blue' | 'green' | 'purple' | 'yellow' | 'gray' | 'red'> = {
  user: 'blue',
  task: 'blue',
  assistant: 'green',
  tool_use: 'purple',
  tool_result: 'yellow',
  system: 'gray',
  error: 'red',
}

function getTypeColor(type: string): 'blue' | 'green' | 'purple' | 'yellow' | 'gray' | 'red' {
  return TYPE_COLORS[type] ?? 'gray'
}

// #45: rely on the structured error signal the backend already stamps onto
// each message (`error` mirrors the tool_result `is_error` flag — see
// stats/formatter.py) plus an explicit `error` type. The old substring scan
// for "error"/"traceback"/"exception" flagged any message that merely
// mentioned the words (e.g. "no errors found"), massively over-counting.
function isErrorMessage(msg: Message): boolean {
  return msg.error === true || msg.type === 'error'
}

type InteractionPanel =
  | { kind: 'loaded'; interactionId: string; message: Message }
  | { kind: 'fetched'; interactionId: string; data: InteractionResponse }
  | { kind: 'loading'; interactionId: string }
  | { kind: 'error'; interactionId: string; message: string }

/**
 * Try to match an interactionId against an in-memory message. The
 * aggregator-side `interaction_id` is a sha256 prefix derived from the
 * user-prompt's timestamp + content, so it won't equal `message_id` /
 * `uuid` directly — but in practice callers (RetryAlertsPanel,
 * OutlierCommandsTable, etc.) sometimes pass `message_id` or `uuid`
 * straight through. We try both before falling back to a network fetch.
 */
function findInteractionInMessages(messages: Message[], id: string): Message | null {
  for (const m of messages) {
    if (m.message_id === id || m.uuid === id) return m
  }
  return null
}

const NO_MESSAGES: Message[] = []
const USUAL_TYPES = ['user', 'assistant', 'tool_use', 'tool_result']

/** Only replies have a model; the server writes "N/A" on the others. */
function hasModel(message: Message): boolean {
  return !!message.model && message.model !== 'N/A'
}

export default function MessagesTab({ projectName, providers }: MessagesTabProps) {
  const [typeFilter, setTypeFilter] = useState('all')
  const [errorsOnly, setErrorsOnly] = useState(false)
  const [selectedMessage, setSelectedMessage] = useState<Message | null>(null)

  // Deep-link state for ?interaction=ID — spec §C24
  const [panel, setPanel] = useState<InteractionPanel | null>(null)
  const [pulse, setPulse] = useState(false)
  const panelRef = useRef<HTMLDivElement | null>(null)
  const pulseTimerRef = useRef<number | null>(null)

  // A message doesn't say which agent it is from, so name one only where there
  // is no choice.
  const activeProvider = providers.length === 1 ? providers[0] : undefined

  const { filters } = useFilters()

  // Server pagination — was unbounded; on a 26K-message project the route
  // returned ~37 MB. We now fetch 500 messages per server page (the route's
  // hard cap) and let DataTable do client-side pagination/sort/filter
  // inside that window. The "Server page N of M" control above the table
  // walks the project when it has more than 500 messages.
  const SERVER_PAGE_SIZE = 500
  const [serverPage, setServerPage] = useState(1)

  // Reset to page 1 whenever the filter set changes so we never land on an
  // out-of-range page after a chip toggle.
  useEffect(() => {
    setServerPage(1)
  }, [filters.providers, filters.models])

  // Fetch one server page at a time. `keepPreviousData` keeps the old page
  // visible while the next one is in flight so the table doesn't blank.
  const { data: pageData, isLoading, error } = useQuery({
    queryKey: ['messagesPage', projectName, serverPage, SERVER_PAGE_SIZE, filters.providers, filters.models],
    queryFn: () => getMessages(
      { page: serverPage, perPage: SERVER_PAGE_SIZE },
      { providers: filters.providers, models: filters.models },
    ),
    placeholderData: keepPreviousData,
  })

  const messages = pageData?.messages ?? NO_MESSAGES
  const totalMessages = pageData?.total ?? 0
  const totalServerPages = pageData?.total_pages ?? 1

  // Apply filters
  const filteredMessages = useMemo(() => {
    let result = messages
    if (typeFilter !== 'all') {
      result = result.filter(m => m.type === typeFilter)
    }
    if (errorsOnly) {
      result = result.filter(isErrorMessage)
    }
    return result
  }, [messages, typeFilter, errorsOnly])

  // ---------------------------------------------------------------------
  // Deep-link handling — read ?interaction= on mount, then react to NAV_EVENT.
  // ---------------------------------------------------------------------

  /** Load (and pulse-highlight) the interaction with the given id. */
  const loadInteraction = useCallback(async (interactionId: string) => {
    if (!interactionId) return
    const localHit = findInteractionInMessages(messages, interactionId)
    if (localHit) {
      setPanel({ kind: 'loaded', interactionId, message: localHit })
    } else {
      setPanel({ kind: 'loading', interactionId })
      try {
        const fetched = await fetchInteraction(interactionId)
        setPanel({ kind: 'fetched', interactionId, data: fetched })
      } catch (e) {
        setPanel({
          kind: 'error',
          interactionId,
          message: e instanceof Error ? e.message : 'Unknown error',
        })
      }
    }
    // Trigger the 2-second pulse highlight. Re-arm cleanly if a previous
    // pulse is still in flight so back-to-back deep-links don't get stuck.
    if (pulseTimerRef.current !== null) {
      window.clearTimeout(pulseTimerRef.current)
    }
    setPulse(true)
    pulseTimerRef.current = window.setTimeout(() => {
      setPulse(false)
      pulseTimerRef.current = null
    }, 2000)
  }, [messages])

  // Mount: read ?interaction= once messages have been retrieved (so we can
  // attempt the in-memory match before falling back to a network fetch).
  useEffect(() => {
    const id = getParam('interaction')
    if (!id) return
    void loadInteraction(id)
    // Intentionally not in deps: we only want this on mount + once messages
    // are populated. `loadInteraction` already closes over `messages`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pageData])

  // Subsequent navigations: NAV_EVENT fired by openInteraction(...)
  useEffect(() => {
    function onNav(e: Event) {
      const ce = e as CustomEvent<NavDetail>
      const detail = ce.detail
      if (!detail || detail.tab !== 'messages') return
      const id = detail.interaction
      if (!id) return
      void loadInteraction(id)
    }
    window.addEventListener(NAV_EVENT, onNav)
    return () => window.removeEventListener(NAV_EVENT, onNav)
  }, [loadInteraction])

  // Scroll the detail panel into view whenever it appears or changes id.
  useEffect(() => {
    if (!panel) return
    panelRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  }, [panel?.interactionId, panel?.kind])

  // Tidy timers on unmount.
  useEffect(() => {
    return () => {
      if (pulseTimerRef.current !== null) {
        window.clearTimeout(pulseTimerRef.current)
      }
    }
  }, [])

  const columns: Column<Message>[] = useMemo(() => [
    {
      key: 'type',
      label: 'Type',
      width: '100px',
      render: (row) => (
        <Badge color={getTypeColor(row.type)} size="sm">
          {row.type}
        </Badge>
      ),
      sortValue: (row) => row.type,
    },
    {
      key: 'content',
      label: 'Content',
      render: (row) => (
        <span className="text-gray-700 dark:text-gray-300 text-xs whitespace-pre-wrap break-words block">
          {row.content.length > 300
            ? row.content.slice(0, 300) + '…'
            : row.content}
        </span>
      ),
    },
    {
      key: 'timestamp',
      label: 'Timestamp',
      width: '160px',
      render: (row) => (
        <span className="text-gray-600 dark:text-gray-400 text-xs whitespace-nowrap">
          {formatTimestamp(row.timestamp)}
        </span>
      ),
      sortValue: (row) => new Date(row.timestamp).getTime(),
    },
    {
      key: 'model',
      label: 'Model',
      // Widened from 140px → 200px to give the provider chip + truncated
      // model id breathing room without the cell forcing horizontal scroll
      // on long Cursor / Gemini ids. Truncation + tooltip preserves the
      // full id on hover so nothing is lost.
      width: '200px',
      render: (row) => (
        hasModel(row) ? (
          <span className="inline-flex items-center gap-1.5 min-w-0">
            {activeProvider && <ProviderChip provider={activeProvider} />}
            <span
              className="text-gray-600 dark:text-gray-400 text-xs truncate"
              title={row.model ?? undefined}
            >
              {formatModelName(row.model ?? '')}
            </span>
          </span>
        ) : (
          <span className="text-gray-500 text-xs">-</span>
        )
      ),
    },
    {
      key: 'session',
      label: 'Session',
      width: '100px',
      render: (row) => (
        <span
          className="text-gray-500 text-xs font-mono"
          title={row.session_id}
        >
          {truncateSessionId(row.session_id)}
        </span>
      ),
    },
    {
      key: 'tools',
      label: 'Tools',
      width: '160px',
      render: (row) => (
        row.tools && row.tools.length > 0 ? (
          <div className="flex flex-wrap gap-1">
            {row.tools.map(tool => {
              const name = typeof tool === 'string' ? tool : tool.name
              return <Badge key={name} color="purple" size="sm">{name}</Badge>
            })}
          </div>
        ) : (
          <span className="text-gray-500 text-xs">-</span>
        )
      ),
    },
  ], [activeProvider])

  const handleRowClick = (row: Message) => {
    setSelectedMessage(row)
  }

  const exportCsv = (rows: Message[]): string => {
    const headers = ['Type', 'Content', 'Timestamp', 'Model', 'Session', 'Tools']
    const lines = [headers.join(',')]
    for (const row of rows) {
      lines.push([
        csvField(row.type),
        csvField(row.content),
        csvField(row.timestamp),
        csvField(row.model ?? ''),
        csvField(row.session_id),
        csvField((row.tools ?? []).map(t => typeof t === 'string' ? t : t.name).join('; ')),
      ].join(','))
    }
    return lines.join('\n')
  }

  // Count message types for filter labels
  const typeCounts = useMemo(() => {
    const counts: Record<string, number> = {}
    for (const m of messages) {
      counts[m.type] = (counts[m.type] ?? 0) + 1
    }
    return counts
  }, [messages])
  // The usual ones first, then whatever else is on the page; the chosen one
  // stays in the list on a page without it.
  const types = useMemo(() => {
    const seen = new Set([...USUAL_TYPES, ...Object.keys(typeCounts).sort()])
    if (typeFilter !== 'all') seen.add(typeFilter)
    return [...seen]
  }, [typeCounts, typeFilter])

  return (
    <div className="space-y-3">
      {/* One-shot pulse-highlight keyframes for the deep-link panel.
          Scoped via a unique class name so it won't collide globally. */}
      <style>{`
        @keyframes su-msg-pulse {
          0%, 100% { box-shadow: 0 0 0 0 rgba(99, 102, 241, 0); }
          50%      { box-shadow: 0 0 0 4px rgba(99, 102, 241, 0.45); }
        }
        .su-msg-pulse-on {
          animation: su-msg-pulse 1s ease-in-out 2;
        }
      `}</style>

      {/* Deep-link detail panel (?interaction=ID) — additive, sits above the table. */}
      {panel && (
        <InteractionPanelView
          panel={panel}
          pulse={pulse}
          onClose={() => setPanel(null)}
          panelRef={panelRef}
        />
      )}

      <div className="flex items-center justify-between gap-2 flex-wrap">
        <h2 className="text-sm font-semibold text-gray-800 dark:text-gray-200">
          All Messages
          <span className="ml-2 text-xs text-gray-500 font-normal">
            {isLoading ? (
              <IconLoader2 size={12} className="inline animate-spin" />
            ) : (
              <>
                {totalMessages.toLocaleString()}
                {filteredMessages.length < messages.length && (
                  <> · {filteredMessages.length.toLocaleString()} of {messages.length.toLocaleString()} shown</>
                )}
              </>
            )}
          </span>
        </h2>

        {/* Server pagination — only shown when the project has more than
            one server page (>500 messages). Visually distinct from the
            DataTable's intra-page nav at the bottom. */}
        {totalServerPages > 1 && (
          <div className="flex items-center gap-2 text-xs text-gray-600 dark:text-gray-400">
            <button
              type="button"
              onClick={() => setServerPage(p => Math.max(1, p - 1))}
              disabled={serverPage <= 1 || isLoading}
              className="inline-flex items-center gap-1 px-2 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 disabled:opacity-50"
              aria-label="Earlier in the list"
            >
              <IconChevronLeft size={12} /> Prev
            </button>
            <span className="tabular-nums">
              {((serverPage - 1) * SERVER_PAGE_SIZE + 1).toLocaleString()}–
              {Math.min(serverPage * SERVER_PAGE_SIZE, totalMessages).toLocaleString()} of{' '}
              {totalMessages.toLocaleString()}
            </span>
            <button
              type="button"
              onClick={() => setServerPage(p => Math.min(totalServerPages, p + 1))}
              disabled={serverPage >= totalServerPages || isLoading}
              className="inline-flex items-center gap-1 px-2 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 disabled:opacity-50"
              aria-label="Later in the list"
            >
              Next <IconChevronRight size={12} />
            </button>
          </div>
        )}
      </div>

      {/* Filter controls */}
      <div className="flex items-center gap-3 flex-wrap">
        <div className="flex items-center gap-2">
          <label className="text-xs text-gray-600 dark:text-gray-400">Type:</label>
          <select
            value={typeFilter}
            onChange={e => setTypeFilter(e.target.value)}
            className="bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded px-2 py-1.5 text-xs text-gray-700 dark:text-gray-300 focus:outline-none focus:border-indigo-500"
          >
            <option value="all">All ({messages.length})</option>
            {types.map(type => (
              <option key={type} value={type}>{type} ({typeCounts[type] ?? 0})</option>
            ))}
          </select>
        </div>

        <label className="flex items-center gap-1.5 text-xs text-gray-600 dark:text-gray-400 cursor-pointer select-none">
          <input
            type="checkbox"
            checked={errorsOnly}
            onChange={e => setErrorsOnly(e.target.checked)}
            className="rounded border-gray-300 dark:border-gray-600 bg-white dark:bg-gray-800 text-indigo-500 focus:ring-indigo-500 focus:ring-offset-0"
          />
          Errors only
        </label>

        {/* #36: Type, Errors-only and the table search all run against the
            current server page (≤500 messages), not the whole project. Make
            that explicit when the project spans more than one server page so
            the counts above aren't read as project-wide. */}
        {totalServerPages > 1 && (
          <span className="text-[11px] text-gray-400 dark:text-gray-500 italic">
            filters look at these {messages.length} messages only
          </span>
        )}
      </div>

      {error && (
        <div className="bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded-lg p-3 text-red-700 dark:text-red-400 text-xs">
          Failed to load the messages: {error instanceof Error ? error.message : 'Unknown error'}
        </div>
      )}

      <DataTable
        columns={columns}
        data={filteredMessages}
        keyFn={(row, index) => `${row.session_id}_${row.uuid || `${row.timestamp}_${index}`}`}
        searchable
        searchPlaceholder="Search this page…"
        searchFn={(row, query) =>
          row.content.toLowerCase().includes(query) ||
          row.type.toLowerCase().includes(query) ||
          (row.model?.toLowerCase().includes(query) ?? false) ||
          row.session_id.toLowerCase().includes(query)
        }
        onRowClick={handleRowClick}
        perPageOptions={[25, 50, 100, 200]}
        defaultPerPage={25}
        exportFilename="messages.csv"
        exportFn={exportCsv}
        emptyMessage="No messages match the current filters"
      />

      {/* Message detail modal */}
      <Modal
        isOpen={!!selectedMessage}
        onClose={() => setSelectedMessage(null)}
        title={selectedMessage ? `${selectedMessage.type} message` : ''}
      >
        {selectedMessage && (
          <div className="space-y-3 max-h-[70vh] overflow-y-auto">
            {/* Metadata */}
            <div className="flex flex-wrap items-center gap-2">
              <Badge color={getTypeColor(selectedMessage.type)} size="md">
                {selectedMessage.type}
              </Badge>
              {hasModel(selectedMessage) && (
                <span className="inline-flex items-center gap-1.5">
                  {activeProvider && <ProviderChip provider={activeProvider} />}
                  <span
                    className="text-xs text-gray-600 dark:text-gray-400 bg-white dark:bg-gray-800 px-2 py-0.5 rounded"
                    title={selectedMessage.model ?? undefined}
                  >
                    {formatModelName(selectedMessage.model ?? '')}
                  </span>
                </span>
              )}
              <span className="text-xs text-gray-500">
                {formatTimestamp(selectedMessage.timestamp)}
              </span>
            </div>

            {/* Session info */}
            <div className="text-xs text-gray-500">
              Session: <span className="font-mono text-gray-600 dark:text-gray-400">{selectedMessage.session_id}</span>
            </div>

            {/* Tokens. A reply logged on several lines counts them on the first. */}
            {selectedMessage.tokens && Object.values(selectedMessage.tokens).some((n) => n > 0) && (
              <div className="text-xs text-gray-500">
                Tokens: in={selectedMessage.tokens.input} out={selectedMessage.tokens.output} cache_read={selectedMessage.tokens.cache_read} cache_create={selectedMessage.tokens.cache_creation}
              </div>
            )}

            {/* Tools */}
            {selectedMessage.tools && selectedMessage.tools.length > 0 && (
              <div className="flex flex-wrap gap-1">
                <span className="text-xs text-gray-500 mr-1">Tools:</span>
                {selectedMessage.tools.map(tool => {
                  const name = typeof tool === 'string' ? tool : tool.name
                  return <Badge key={name} color="purple" size="sm">{name}</Badge>
                })}
              </div>
            )}

            {/* Content */}
            <div className="border-t border-gray-200 dark:border-gray-700 pt-3">
              {selectedMessage.type === 'assistant' ? (
                <Markdown content={selectedMessage.content} />
              ) : (
                <pre className="text-gray-700 dark:text-gray-300 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed">
                  {selectedMessage.content}
                </pre>
              )}
            </div>
          </div>
        )}
      </Modal>
    </div>
  )
}

// ---------------------------------------------------------------------------
// Detail panel for the deep-linked interaction (?interaction=ID).
// Renders above the paginated list; pulse-highlights for 2s on appearance.
// ---------------------------------------------------------------------------

interface InteractionPanelViewProps {
  panel: InteractionPanel
  pulse: boolean
  onClose: () => void
  panelRef: React.MutableRefObject<HTMLDivElement | null>
}

function InteractionPanelView({ panel, pulse, onClose, panelRef }: InteractionPanelViewProps) {
  const pulseClass = pulse ? 'su-msg-pulse-on' : ''

  return (
    <div
      ref={panelRef}
      className={`bg-indigo-950/30 border border-indigo-800/60 rounded-lg p-3 space-y-2 ${pulseClass}`}
      data-testid="interaction-panel"
      data-interaction-id={panel.interactionId}
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex items-center gap-2 flex-wrap">
          <Badge color="purple" size="sm">prompt</Badge>
          <code className="text-[10px] text-indigo-300 font-mono">{panel.interactionId}</code>
          {panel.kind === 'loading' && (
            <span className="text-xs text-gray-600 dark:text-gray-400 inline-flex items-center gap-1">
              <IconLoader2 size={12} className="animate-spin" /> loading…
            </span>
          )}
          {panel.kind === 'loaded' && (
            <span className="text-[10px] text-gray-500 uppercase tracking-wider">on page</span>
          )}
          {panel.kind === 'fetched' && (
            <span className="text-[10px] text-gray-500 uppercase tracking-wider">fetched</span>
          )}
        </div>
        <button
          onClick={onClose}
          className="text-gray-500 hover:text-gray-700 dark:hover:text-gray-300 p-0.5 rounded"
          title="Close"
          aria-label="Close interaction panel"
        >
          <IconX size={14} />
        </button>
      </div>

      {panel.kind === 'loading' && (
        <div className="text-xs text-gray-500">Fetching interaction details…</div>
      )}

      {panel.kind === 'error' && (
        <div className="bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded p-2 text-red-700 dark:text-red-400 text-xs">
          Failed to load interaction <code>{panel.interactionId}</code>: {panel.message}
        </div>
      )}

      {panel.kind === 'loaded' && (
        <LoadedMessageView message={panel.message} />
      )}

      {panel.kind === 'fetched' && (
        <InteractionView ix={panel.data} />
      )}
    </div>
  )
}

function LoadedMessageView({ message }: { message: Message }) {
  return (
    <div className="space-y-1.5">
      <div className="flex items-center gap-2 flex-wrap">
        <Badge color={getTypeColor(message.type)} size="sm">{message.type}</Badge>
        {hasModel(message) && (
          <span
            className="text-[10px] text-gray-600 dark:text-gray-400 bg-white dark:bg-gray-800 px-1.5 py-0.5 rounded"
            title={message.model ?? undefined}
          >
            {formatModelName(message.model ?? '')}
          </span>
        )}
        <span className="text-[10px] text-gray-500">{formatTimestamp(message.timestamp)}</span>
        <span className="text-[10px] text-gray-500 font-mono" title={message.session_id}>
          session {truncateSessionId(message.session_id)}
        </span>
      </div>
      <pre className="text-gray-700 dark:text-gray-300 whitespace-pre-wrap break-words font-mono text-xs leading-relaxed max-h-60 overflow-y-auto">
        {message.content}
      </pre>
    </div>
  )
}
