// The status chip in the header: whether new sessions are read, and while older
// ones still are, how far that is. A click shows what the store holds.

import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import {
  EtlPipelineNotReadyError,
  etlHealthColor,
  formatEtlBadgeText,
} from '../../services/api'
import { useEtlStatus } from '../../hooks/useEtlStatus'
import type { EtlStatusResponse } from '../../types/api'

export default function EtlStatusBadge() {
  const [popoverOpen, setPopoverOpen] = useState(false)
  const popoverRef = useRef<HTMLDivElement>(null)
  const previousHealth = useRef<string | null>(null)
  const [toast, setToast] = useState<string | null>(null)

  const queryClient = useQueryClient()
  const { data, error, isLoading } = useEtlStatus()

  // What the page shows was asked for before the last sessions were in.
  useEffect(() => {
    if (!data) return
    const previous = previousHealth.current
    previousHealth.current = data.health
    if (previous !== 'syncing' || data.health !== 'live') return
    void queryClient.invalidateQueries({ predicate: (query) => query.queryKey[0] !== 'etl-status' })
    setToast('All sessions are read')
    const timer = window.setTimeout(() => setToast(null), 3500)
    return () => window.clearTimeout(timer)
  }, [data, queryClient])

  // Click-outside to close the popover.
  useEffect(() => {
    if (!popoverOpen) return
    function handler(e: MouseEvent) {
      if (popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setPopoverOpen(false)
      }
    }
    document.addEventListener('mousedown', handler)
    return () => document.removeEventListener('mousedown', handler)
  }, [popoverOpen])

  // Route-not-ready state — render disabled chip, swallow the error.
  if (error instanceof EtlPipelineNotReadyError) {
    return (
      <div
        className="hidden md:inline-flex items-center gap-1.5 px-2 py-1 text-[11px] rounded border border-gray-300 dark:border-gray-700 bg-gray-100/60 dark:bg-gray-800/40 text-gray-500 dark:text-gray-500"
        title="This server does not say whether it reads new sessions."
        aria-label="Status unknown"
      >
        <span className="h-1.5 w-1.5 rounded-full bg-gray-400 dark:bg-gray-600" aria-hidden="true" />
        <span className="hidden lg:inline">Status unknown</span>
      </div>
    )
  }

  // Generic failure state — keep the badge visible but red so the user
  // notices, with the underlying error in the title attribute.
  if (error) {
    return (
      <div
        className="inline-flex items-center gap-1.5 px-2 py-1 text-[11px] rounded border border-red-300 dark:border-red-800 bg-red-50 dark:bg-red-900/20 text-red-700 dark:text-red-400"
        title={`The server does not answer: ${error instanceof Error ? error.message : String(error)}`}
        aria-label="The server does not answer"
      >
        <span className="h-1.5 w-1.5 rounded-full bg-red-500" aria-hidden="true" />
        <span className="hidden sm:inline">No answer from the server</span>
      </div>
    )
  }

  if (isLoading || !data) {
    return (
      <div
        className="inline-flex items-center gap-1.5 px-2 py-1 text-[11px] rounded border border-gray-300 dark:border-gray-700 bg-white dark:bg-gray-800 text-gray-500"
        aria-label="Loading the status"
      >
        <span className="h-1.5 w-1.5 rounded-full bg-gray-400 dark:bg-gray-600 animate-pulse" aria-hidden="true" />
        <span className="hidden sm:inline">…</span>
      </div>
    )
  }

  const colour = etlHealthColor(data.health)
  const text = formatEtlBadgeText(data)

  // Tailwind fragments per badge colour. Done inline so the colour set is
  // discoverable in one place; the four health states map 1:1 to four
  // tailwind class strings.
  const badgeBg: Record<string, string> = {
    green:
      'border-green-300 bg-green-50 text-green-800 dark:border-green-800 dark:bg-green-900/30 dark:text-green-300',
    blue: 'border-blue-300 bg-blue-50 text-blue-800 dark:border-blue-800 dark:bg-blue-900/30 dark:text-blue-300',
    yellow:
      'border-yellow-300 bg-yellow-50 text-yellow-800 dark:border-yellow-800 dark:bg-yellow-900/30 dark:text-yellow-300',
    red: 'border-red-300 bg-red-50 text-red-700 dark:border-red-800 dark:bg-red-900/20 dark:text-red-400',
  }

  return (
    <div className="relative" ref={popoverRef}>
      <button
        type="button"
        onClick={() => setPopoverOpen(v => !v)}
        className={`inline-flex items-center gap-1.5 px-2 py-1 text-[11px] rounded border transition-colors ${badgeBg[colour.badge]}`}
        title={text}
        aria-label={text}
        aria-expanded={popoverOpen}
      >
        <span
          className={`h-1.5 w-1.5 rounded-full ${colour.dot} ${colour.pulse ? 'animate-pulse' : ''}`}
          aria-hidden="true"
        />
        <span className="hidden sm:inline whitespace-nowrap">{text}</span>
      </button>

      {popoverOpen && <EtlStatusPopover data={data} />}

      {toast && (
        <div
          role="status"
          className="absolute right-0 top-full mt-2 z-50 px-3 py-1.5 rounded border border-green-300 dark:border-green-800 bg-green-50 dark:bg-green-950 text-[11px] text-green-800 dark:text-green-300 shadow-lg whitespace-nowrap"
        >
          {toast}
        </div>
      )}
    </div>
  )
}

function EtlStatusPopover({ data }: { data: EtlStatusResponse }) {
  const { watcher, events, coverage } = data
  const providers = Object.entries(events.by_provider).sort(([, a], [, b]) => b - a)
  const updated = watcher.last_refresh_ts ? new Date(watcher.last_refresh_ts) : null
  const facts: Array<[string, string]> = [
    ['Last new data', updated ? updated.toLocaleString() : 'none yet'],
    ['Projects', (coverage?.projects ?? 0).toLocaleString()],
    ['Model replies with a cost', events.total.toLocaleString()],
  ]

  return (
    <div
      className="absolute right-0 top-full mt-2 w-80 z-50 bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-700 rounded-lg shadow-xl text-xs"
      role="dialog"
      aria-label="What the store holds"
    >
      <div className="px-3 py-2 border-b border-gray-200 dark:border-gray-700 text-gray-700 dark:text-gray-300">
        {watcher.running ? (
          'Sessions are read as your agents write them.'
        ) : (
          <>
            Nothing reads new sessions now. Start the dashboard with{' '}
            <code className="font-mono">stax start</code>, without <code className="font-mono">--no-watcher</code>.
          </>
        )}
      </div>
      <dl className="px-3 py-2 border-b border-gray-200 dark:border-gray-700 space-y-1">
        {facts.map(([name, value]) => (
          <div key={name} className="flex items-center justify-between gap-3">
            <dt className="text-gray-600 dark:text-gray-400">{name}</dt>
            <dd className="text-gray-800 dark:text-gray-200 tabular-nums">{value}</dd>
          </div>
        ))}
      </dl>
      <div className="px-3 py-2">
        <div className="text-gray-600 dark:text-gray-400 mb-1.5">Replies by agent</div>
        {providers.length === 0 ? (
          <div className="text-gray-500 italic">None yet.</div>
        ) : (
          <ul className="space-y-1">
            {providers.map(([provider, count]) => (
              <li key={provider} className="flex items-center justify-between">
                <span className="text-gray-700 dark:text-gray-300">{provider}</span>
                <span className="text-gray-500 tabular-nums">{count.toLocaleString()}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  )
}
