import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { IconScale } from '@tabler/icons-react'
import { getCompare, type ComparePeriod } from '../../services/api'
import type { ModelStats } from '../../types/api'
import LoadingSpinner from '../common/LoadingSpinner'
import EmptyState from '../common/EmptyState'
import ProviderChip from '../common/ProviderChip'
import ScopeToggle, { type Scope } from '../common/ScopeToggle'
import { formatCost, formatNumber, formatModelName } from '../../services/format'
import { useCurrency } from '../../services/currency'
import { shortenModelId } from '../../services/providerStyle'
import { useFilters } from '../../services/filters'
import ModelWinsPanel from './ModelWinsPanel'

// ---------------------------------------------------------------------------
// CompareTab — v0.6.1 multi-provider polish.
//
// Surfaces `GET /api/compare`. The route already sorts rows by `total_cost`
// desc and emits one row per `(provider, model)` pair, so by default we
// render that shape verbatim ("Agent × Model"). The new "Group by" toggle
// also offers a "Model only" mode that client-side aggregates the rows by
// `model` alone — useful for "what's my total Opus spend regardless of
// which agent invoked it".
//
// The group-by UI matters because the same model id (e.g.
// `claude-4.5-sonnet-thinking`) can show up under both `claude` and
// `cursor`; collapsing them silently was hiding the per-agent efficiency
// comparison the dashboard exists to surface.
// ---------------------------------------------------------------------------

const PERIODS: { id: ComparePeriod; label: string }[] = [
  { id: 'today', label: 'Today' },
  { id: 'week', label: '7d' },
  { id: 'month', label: '30d' },
  { id: 'all', label: 'All' },
]

type GroupMode = 'agent_model' | 'model_only'

/** A fraction, 0..1, as a percentage. */
function formatPercent(value: number): string {
  return Number.isFinite(value) ? `${(value * 100).toFixed(1)}%` : '—'
}

interface ColumnHeaderProps {
  label: string
  align?: 'left' | 'right'
  hint?: string
}

function ColumnHeader({ label, align = 'left', hint }: ColumnHeaderProps) {
  return (
    <th
      className={`px-3 py-2 text-[10px] uppercase tracking-wider text-gray-500 font-medium ${
        align === 'right' ? 'text-right' : 'text-left'
      }`}
      title={hint}
    >
      {label}
    </th>
  )
}

interface CompareRowProps {
  row: ModelStats
  showProviderChip: boolean
  currency: ReturnType<typeof useCurrency>['currency']
  onSelect?: (row: ModelStats) => void
}

function CompareRow({ row, showProviderChip, currency, onSelect }: CompareRowProps) {
  const clickable = !!onSelect
  return (
    <tr
      onClick={onSelect ? () => onSelect(row) : undefined}
      className={`border-t border-gray-200 dark:border-gray-800 hover:bg-gray-50 dark:hover:bg-gray-800/40 ${
        clickable ? 'cursor-pointer' : ''
      }`}
      title={clickable ? 'Click to filter the dashboard to this (provider, model)' : undefined}
    >
      <td className="px-3 py-2">
        <div className="inline-flex items-center gap-2 min-w-0">
          {showProviderChip && <ProviderChip provider={row.provider} />}
          <span
            className="text-xs text-gray-800 dark:text-gray-200 truncate"
            title={row.model}
          >
            {formatModelName(row.model)}
          </span>
        </div>
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatNumber(row.sessions)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatNumber(row.calls)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatPercent(row.one_shot_pct)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {row.sessions ? row.calls_per_session.toFixed(1) : '—'}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatPercent(row.cache_hit_rate)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatCost(row.cost_per_call, currency)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums text-gray-700 dark:text-gray-300">
        {formatCost(row.cost_per_session, currency)}
      </td>
      <td className="px-3 py-2 text-right text-sm tabular-nums font-medium text-gray-900 dark:text-gray-100">
        {formatCost(row.total_cost, currency)}
      </td>
    </tr>
  )
}

/** One row per model instead of one per agent and model. */
function aggregateByModel(rows: ModelStats[]): ModelStats[] {
  const grouped = new Map<string, ModelStats[]>()
  for (const row of rows) {
    grouped.set(row.model, [...(grouped.get(row.model) ?? []), row])
  }
  const ratio = (part: number, whole: number) => (whole ? part / whole : 0)
  return [...grouped].map(([model, parts]) => {
    const sum = (of: (row: ModelStats) => number) => parts.reduce((n, row) => n + of(row), 0)
    const sessions = sum(r => r.sessions)
    const calls = sum(r => r.calls)
    const totalCost = sum(r => r.total_cost)
    const totalTokens = sum(r => r.total_tokens)
    return {
      model,
      provider: '(combined)',
      sessions,
      calls,
      one_shot_pct: ratio(sum(r => r.one_shot_pct * r.sessions), sessions),
      calls_per_session: ratio(sum(r => r.calls_per_session * r.sessions), sessions),
      // Weighted by all tokens; the few that were output make no difference.
      cache_hit_rate: ratio(sum(r => r.cache_hit_rate * r.total_tokens), totalTokens),
      cost_per_call: ratio(totalCost, calls),
      cost_per_session: ratio(totalCost, sessions),
      total_cost: totalCost,
      total_tokens: totalTokens,
    }
  }).sort((a, b) => b.total_cost - a.total_cost)
}

interface GroupToggleProps {
  mode: GroupMode
  onChange: (m: GroupMode) => void
}

function GroupToggle({ mode, onChange }: GroupToggleProps) {
  const options: { id: GroupMode; label: string; hint: string }[] = [
    {
      id: 'agent_model',
      label: 'Agent × Model',
      hint: 'One row per (provider, model) — same model under different agents shown separately.',
    },
    {
      id: 'model_only',
      label: 'Model only',
      hint: 'Sum across providers for the same model id.',
    },
  ]
  return (
    <div
      className="inline-flex rounded-md border border-gray-200 dark:border-gray-700 overflow-hidden"
      role="group"
      aria-label="Compare grouping"
    >
      {options.map((o) => (
        <button
          key={o.id}
          type="button"
          onClick={() => onChange(o.id)}
          aria-pressed={o.id === mode}
          title={o.hint}
          className={`px-3 py-1.5 text-xs font-medium transition-colors ${
            o.id === mode
              ? 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
              : 'bg-white dark:bg-gray-900 text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
          }`}
        >
          {o.label}
        </button>
      ))}
    </div>
  )
}

export default function CompareTab({ projectName }: { projectName: string }) {
  const { currency } = useCurrency()
  const { filters, setProviders, setModels } = useFilters()
  const [period, setPeriod] = useState<ComparePeriod>('month')
  const [groupMode, setGroupMode] = useState<GroupMode>('agent_model')
  const [scope, setScope] = useState<Scope>('project')
  const project = scope === 'project' ? projectName : undefined

  const { data, isLoading, error } = useQuery({
    queryKey: ['compare', period, project, filters.providers],
    queryFn: () => getCompare(period, { providers: filters.providers }, project),
    staleTime: 60_000,
  })

  // Apply client-side filters: backend's `?provider=` only handles a single
  // value; multi-select scoping happens here. Same for the model filter,
  // which the route doesn't read at all.
  const filteredRows = useMemo(() => {
    if (!data) return [] as ModelStats[]
    let rows = data.models
    if (filters.providers.length > 0) {
      const wanted = new Set(filters.providers)
      rows = rows.filter((r) => wanted.has((r.provider ?? '').toLowerCase()))
    }
    if (filters.models.length > 0) {
      const wanted = new Set(filters.models)
      rows = rows.filter((r) => wanted.has((r.model ?? '').toLowerCase()))
    }
    return rows
  }, [data, filters])

  const visibleRows = useMemo(() => {
    if (groupMode === 'agent_model') return filteredRows
    return aggregateByModel(filteredRows)
  }, [filteredRows, groupMode])

  // Click-to-filter: pin (provider, model) for the row. The Compare tab
  // stays put — but every other tab's data scopes to the chosen pair the
  // moment the user clicks somewhere else.
  const handleRowClick = (row: ModelStats) => {
    if (row.provider && row.provider !== '(combined)') {
      setProviders([row.provider])
    }
    if (row.model) {
      setModels([row.model])
    }
  }

  return (
    <div className="space-y-4">
      {/* Header strip — group-by + period selectors + tab description */}
      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div className="flex items-center gap-2">
          <IconScale size={16} className="text-gray-500" />
          <h2 className="text-sm font-semibold text-gray-800 dark:text-gray-200">
            Per-model comparison
          </h2>
          <span className="text-xs text-gray-500">
            sessions, calls, cache and cost, side by side
          </span>
        </div>
        <div className="flex items-center gap-2 flex-wrap">
          <ScopeToggle scope={scope} onChange={setScope} />
          <GroupToggle mode={groupMode} onChange={setGroupMode} />
          <div
            className="inline-flex rounded-md border border-gray-200 dark:border-gray-700 overflow-hidden"
            role="group"
            aria-label="Compare period"
          >
            {PERIODS.map(p => (
              <button
                key={p.id}
                type="button"
                onClick={() => setPeriod(p.id)}
                className={`px-3 py-1.5 text-xs font-medium transition-colors ${
                  p.id === period
                    ? 'bg-indigo-500/10 text-indigo-600 dark:text-indigo-400'
                    : 'bg-white dark:bg-gray-900 text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                }`}
              >
                {p.label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {isLoading && <LoadingSpinner message="Loading compare data..." />}

      {error && (
        <div className="bg-red-50 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded-lg p-3 text-red-700 dark:text-red-400 text-sm">
          Failed to load compare data: {error instanceof Error ? error.message : 'Unknown error'}
        </div>
      )}

      {!isLoading && !error && data && data.models.length === 0 && (
        <EmptyState
          icon={<IconScale size={28} />}
          title="No sessions in window"
          description="Try a wider period, or run a session in this window to populate the comparison."
        />
      )}

      {!isLoading && !error && data && data.models.length > 0 && (
        <div className="overflow-x-auto rounded-lg border border-gray-200 dark:border-gray-800">
          <table className="w-full text-sm">
            <thead className="bg-gray-50 dark:bg-gray-800/60">
              <tr>
                <ColumnHeader
                  label={groupMode === 'agent_model' ? 'Agent × Model' : 'Model'}
                  hint={
                    groupMode === 'agent_model'
                      ? 'Provider chip + model id. Same model under different providers renders as distinct rows.'
                      : 'Aggregated across all providers per model id.'
                  }
                />
                <ColumnHeader label="Sessions" align="right" />
                <ColumnHeader label="Calls" align="right" />
                <ColumnHeader
                  label="1-shot %"
                  align="right"
                  hint="Sessions with a single reply"
                />
                <ColumnHeader
                  label="Calls/session"
                  align="right"
                  hint="How many replies a session took on average"
                />
                <ColumnHeader
                  label="Cache %"
                  align="right"
                  hint="Share of the tokens sent that came from the cache"
                />
                <ColumnHeader label="$/call" align="right" />
                <ColumnHeader label="$/session" align="right" />
                <ColumnHeader label="Total" align="right" />
              </tr>
            </thead>
            <tbody>
              {visibleRows.map(row => (
                <CompareRow
                  key={
                    groupMode === 'agent_model'
                      ? `${row.model}|${row.provider}`
                      : `model|${row.model}`
                  }
                  row={row}
                  showProviderChip={groupMode === 'agent_model'}
                  currency={currency}
                  onSelect={groupMode === 'agent_model' ? handleRowClick : undefined}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}

      {/* "Which model wins" — outcome-aware benchmark beneath the cost table. */}
      <ModelWinsPanel />
    </div>
  )
}

// Exported for tests so the aggregator math doesn't need to be re-derived.
export { aggregateByModel }
