import { Fragment, useEffect, useState } from 'react'
import { useQuery, keepPreviousData } from '@tanstack/react-query'
import {
  IconAlertTriangle,
  IconChevronDown,
  IconChevronLeft,
  IconChevronRight,
  IconSortAscending,
  IconSortDescending,
} from '@tabler/icons-react'
import type { CommandRow } from '../../types/api'
import { getCommands, type CommandSort } from '../../services/api'
import { useCurrency } from '../../services/currency'
import { useFilters } from '../../services/filters'
import { formatCost, formatModelName, formatNumber } from '../../services/format'
import EmptyState from '../common/EmptyState'
import InteractionView, { fetchInteraction, formatTimestamp } from '../common/InteractionView'
import LoadingSpinner from '../common/LoadingSpinner'

interface CommandsTabProps {
  projectName: string
}

const PER_PAGE = 50

const SORTED_COLUMNS: { sort: CommandSort; label: string; width: string }[] = [
  { sort: 'time', label: 'When', width: 'w-36' },
  { sort: 'steps', label: 'Steps', width: 'w-20' },
  { sort: 'tools', label: 'Tools', width: 'w-20' },
  { sort: 'tokens', label: 'Tokens', width: 'w-24' },
  { sort: 'cost', label: 'Cost', width: 'w-24' },
]

function totalTokens(row: CommandRow): number {
  const t = row.tokens
  return (t.input ?? 0) + (t.output ?? 0) + (t.cache_creation ?? 0) + (t.cache_read ?? 0)
}

/** The prompt in full and what was done for it, read when a row is opened. */
function CommandDetail({ id }: { id: string }) {
  const { data, isLoading, error } = useQuery({
    queryKey: ['interaction', id],
    queryFn: () => fetchInteraction(id),
    staleTime: 60_000,
  })
  if (isLoading) return <LoadingSpinner size="sm" message="Loading..." />
  if (error || !data) {
    return (
      <div className="text-xs text-red-700 dark:text-red-400">
        Failed to load it: {error instanceof Error ? error.message : 'unknown error'}
      </div>
    )
  }
  return <InteractionView ix={data} />
}

/**
 * Everything you asked for in this project, and what each prompt took. The
 * server sorts and pages, so the order is that of all prompts and not of the
 * page.
 */
export default function CommandsTab({ projectName }: CommandsTabProps) {
  const { currency } = useCurrency()
  const { filters } = useFilters()
  const [sort, setSort] = useState<CommandSort>('time')
  const [order, setOrder] = useState<'asc' | 'desc'>('desc')
  const [page, setPage] = useState(0)
  const [openId, setOpenId] = useState<string | null>(null)

  useEffect(() => {
    setPage(0)
  }, [filters.providers, filters.models])

  const { data, isLoading, isFetching, error } = useQuery({
    queryKey: ['commands', projectName, sort, order, page, filters.providers, filters.models],
    queryFn: () =>
      getCommands(
        { sort, order, offset: page * PER_PAGE, limit: PER_PAGE },
        { providers: filters.providers, models: filters.models },
      ),
    placeholderData: keepPreviousData,
  })

  const sortBy = (column: CommandSort) => {
    if (column === sort) {
      setOrder((o) => (o === 'desc' ? 'asc' : 'desc'))
    } else {
      setSort(column)
      setOrder('desc')
    }
    setPage(0)
  }

  if (isLoading) return <LoadingSpinner size="md" message="Reading the project's prompts..." />
  if (error) {
    return (
      <div className="bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded-lg p-3 text-red-700 dark:text-red-400 text-xs">
        Failed to load the commands: {error instanceof Error ? error.message : 'unknown error'}
      </div>
    )
  }
  const rows = data?.commands ?? []
  const total = data?.total ?? 0
  if (total === 0) {
    return <EmptyState title="No commands" description="No prompt of yours was found in this project." />
  }
  const pages = Math.ceil(total / PER_PAGE)

  return (
    <div className="space-y-2" data-testid="commands-tab">
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <h2 className="text-sm font-semibold text-gray-800 dark:text-gray-200">
          Commands
          <span className="ml-2 text-xs text-gray-500 font-normal">
            {total.toLocaleString()} prompt{total === 1 ? '' : 's'}, with what was done for each
          </span>
        </h2>
        {pages > 1 && (
          <div className="flex items-center gap-2 text-xs text-gray-600 dark:text-gray-400">
            <button
              type="button"
              onClick={() => setPage((p) => Math.max(0, p - 1))}
              disabled={page === 0}
              className="inline-flex items-center gap-1 px-2 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 disabled:opacity-50"
            >
              <IconChevronLeft size={12} /> Prev
            </button>
            <span className="tabular-nums">
              Page {page + 1} of {pages}
            </span>
            <button
              type="button"
              onClick={() => setPage((p) => Math.min(pages - 1, p + 1))}
              disabled={page >= pages - 1}
              className="inline-flex items-center gap-1 px-2 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 disabled:opacity-50"
            >
              Next <IconChevronRight size={12} />
            </button>
          </div>
        )}
      </div>

      <div
        className={`overflow-x-auto rounded-lg border border-gray-200 dark:border-gray-800 ${isFetching ? 'opacity-60' : ''}`}
      >
        <table className="w-full text-xs">
          <thead className="bg-gray-100/70 dark:bg-gray-800/50 text-gray-600 dark:text-gray-400">
            <tr>
              <th className="px-3 py-2 text-left font-medium">Prompt</th>
              <th className="px-3 py-2 text-left font-medium w-40">Model</th>
              {SORTED_COLUMNS.map((column) => (
                <th
                  key={column.sort}
                  className={`px-3 py-2 font-medium ${column.width} ${column.sort === 'time' ? 'text-left' : 'text-right'}`}
                  aria-sort={sort === column.sort ? (order === 'desc' ? 'descending' : 'ascending') : 'none'}
                >
                  <button
                    type="button"
                    onClick={() => sortBy(column.sort)}
                    className="inline-flex items-center gap-1 hover:text-gray-900 dark:hover:text-gray-100"
                  >
                    {column.label}
                    {sort === column.sort &&
                      (order === 'desc' ? <IconSortDescending size={12} /> : <IconSortAscending size={12} />)}
                  </button>
                </th>
              ))}
            </tr>
          </thead>
          <tbody className="divide-y divide-gray-200 dark:divide-gray-800">
            {rows.map((row) => {
              // A resumed session repeats the prompts of the one before.
              const key = `${row.session_id}:${row.interaction_id}`
              const open = openId === key
              return (
                <Fragment key={key}>
                  <tr
                    onClick={() => setOpenId(open ? null : key)}
                    className="cursor-pointer align-top hover:bg-gray-100/60 dark:hover:bg-gray-800/40"
                  >
                    <td className="px-3 py-2 text-gray-700 dark:text-gray-300">
                      <button type="button" aria-expanded={open} className="flex items-start gap-1.5 text-left min-w-0">
                        {open ? (
                          <IconChevronDown size={14} className="text-gray-500 mt-0.5 shrink-0" />
                        ) : (
                          <IconChevronRight size={14} className="text-gray-500 mt-0.5 shrink-0" />
                        )}
                        <span className="break-words min-w-0">{row.prompt_preview || '(no text)'}</span>
                        {row.had_error && (
                          <IconAlertTriangle
                            size={13}
                            className="text-amber-500 mt-0.5 shrink-0"
                            aria-label="A tool call failed on the way"
                          />
                        )}
                      </button>
                    </td>
                    <td className="px-3 py-2 text-gray-600 dark:text-gray-400" title={row.models_used.join(', ')}>
                      {row.models_used.map(formatModelName).join(', ') || '-'}
                    </td>
                    <td className="px-3 py-2 text-gray-600 dark:text-gray-400 whitespace-nowrap">
                      {formatTimestamp(row.timestamp)}
                    </td>
                    <td className="px-3 py-2 text-right tabular-nums">{row.steps.toLocaleString()}</td>
                    <td className="px-3 py-2 text-right tabular-nums">{row.tools_used.toLocaleString()}</td>
                    <td className="px-3 py-2 text-right tabular-nums">{formatNumber(totalTokens(row))}</td>
                    <td className="px-3 py-2 text-right tabular-nums">{formatCost(row.cost, currency)}</td>
                  </tr>
                  {open && (
                    <tr>
                      <td colSpan={7} className="px-4 py-3 bg-gray-50 dark:bg-gray-900/40">
                        <CommandDetail id={row.interaction_id} />
                      </td>
                    </tr>
                  )}
                </Fragment>
              )
            })}
          </tbody>
        </table>
      </div>
    </div>
  )
}
