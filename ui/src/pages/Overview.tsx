import { useState, useEffect, useMemo, lazy, Suspense } from 'react'
import { useNavigate } from 'react-router-dom'
import { useQuery, useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { IconRefresh, IconArrowUp, IconArrowDown, IconSearch } from '@tabler/icons-react'
import { getProjects, getAllProjects, refreshData, getGlobalStats, getCommandsDaily } from '../services/api'
import { formatProjectName, getNameMode, setNameMode as persistNameMode } from '../services/nameMode'
import type { NameMode } from '../services/nameMode'
import type { Project } from '../types/api'
import LoadingSpinner from '../components/common/LoadingSpinner'
import EmptyState from '../components/common/EmptyState'
import ProviderChip from '../components/common/ProviderChip'
// The two trend charts are recharts-backed (~444KB). Lazy-load them so landing
// on "/" paints the page shell, KPI cards, filters and table immediately while
// the charts stream in behind a <Suspense> boundary — recharts is no longer a
// static import of the Overview chunk, only of these async chart chunks.
const OverviewTokenChart = lazy(() => import('./OverviewTokenChart'))
const OverviewCostChart = lazy(() => import('./OverviewCostChart'))

type SortField = 'display_name' | 'last_modified' | 'total_cost' | 'total_commands' | 'total_size_mb'
type SortDir = 'asc' | 'desc'
type DateRange = '7d' | '30d' | '90d' | 'all'
const NAME_MODES: { key: NameMode; label: string }[] = [
  { key: 'name', label: 'Name' },
  { key: 'path', label: 'Path' },
  { key: 'anon', label: 'Anon' },
]

const DATE_PRESETS: { key: DateRange; label: string }[] = [
  { key: '7d', label: '7 days' },
  { key: '30d', label: '30 days' },
  { key: '90d', label: '90 days' },
  { key: 'all', label: 'All time' },
]

// Audit #12: walk `/api/projects?include_stats=true` in bounded pages instead
// of pulling the entire (hundreds-of-projects) payload in one request. Stores
// with <= one page load everything on first fetch — identical UX; larger
// stores get a "Load more" affordance below the table that appends the next
// page. Kept under the backend's hard max so a page request is never clamped.
const PROJECTS_PAGE_SIZE = 100

// Keep only the projects whose last activity is at/after `cutoff`. Shared by
// the KPI count (which measures the loaded set) and the table's row list
// (which measures whichever pool is in scope — see `searchPool`).
function withinRange(list: Project[], cutoff: Date | null): Project[] {
  if (!cutoff) return list
  const cutoffTs = cutoff.getTime() / 1000
  return list.filter(p => p.last_modified >= cutoffTs)
}

function daysAgo(n: number): Date {
  const d = new Date()
  d.setDate(d.getDate() - n)
  d.setHours(0, 0, 0, 0)
  return d
}

function rangeCutoff(range: DateRange): Date | null {
  if (range === '7d') return daysAgo(7)
  if (range === '30d') return daysAgo(30)
  if (range === '90d') return daysAgo(90)
  return null
}

function formatDate(ts: number): string {
  return new Date(ts * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' })
}

// #60: token/cost formatting comes from the shared services/format module —
// this page used to carry its own uppercase-`K` formatTokens clone.
import { formatCost, formatModelName, formatTokens } from '../services/format'
import FilterBar from '../components/common/FilterBar'
import ReadingBanner from '../components/common/ReadingBanner'
import { useEtlStatus } from '../hooks/useEtlStatus'
import { useFilters } from '../services/filters'
import { useCurrency } from '../services/currency'

function formatDuration(firstDate: string | undefined, lastDate: string | undefined): string {
  if (!firstDate || !lastDate) return '-'
  const ms = new Date(lastDate).getTime() - new Date(firstDate).getTime()
  const days = Math.floor(ms / (1000 * 60 * 60 * 24))
  if (days < 1) return '<1d'
  if (days < 30) return `${days}d`
  const months = Math.floor(days / 30)
  const remDays = days % 30
  if (months < 12) return remDays > 0 ? `${months}mo ${remDays}d` : `${months}mo`
  return `${Math.floor(months / 12)}y ${months % 12}mo`
}

function rangeLabel(range: DateRange, firstUse: string | undefined): string {
  if (range === 'all' && firstUse) {
    const d = new Date(firstUse)
    return `Since ${d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' })}`
  }
  const preset = DATE_PRESETS.find(p => p.key === range)
  return preset ? `Last ${preset.label}` : ''
}

// Debounce a fast-changing value (the search box) so the filter/sort memos and
// chart re-renders don't fire on every keystroke. Mirrors the dep-free local
// hook in SessionsTab.
function useDebounce<T>(value: T, delay: number): T {
  const [debounced, setDebounced] = useState(value)
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(value), delay)
    return () => clearTimeout(timer)
  }, [value, delay])
  return debounced
}

export default function Overview() {
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const { currency } = useCurrency()
  const [search, setSearch] = useState('')
  const [sortField, setSortField] = useState<SortField>('last_modified')
  const [sortDir, setSortDir] = useState<SortDir>('desc')
  const [page, setPage] = useState(1)
  const [perPage, setPerPage] = useState(20)
  const [dateRange, setDateRange] = useState<DateRange>('30d')
  // Single source of truth for the model filter is FilterBar
  // (FiltersProvider, URL-synced). The first selected model — if any —
  // narrows Overview's per-model cost timeline; "all" means no model
  // filter is active.
  const { filters } = useFilters()
  const selectedModel = filters.models[0] ?? 'all'
  // #57: the model filter only has data to scope COST (daily_costs.by_model).
  // Tokens/commands/table have no per-model breakdown, so this label drives the
  // "all models" markers that say which widgets ignore the filter.
  const modelFilterLabel = selectedModel !== 'all' ? formatModelName(selectedModel) : null
  const [nameMode, setNameModeLocal] = useState<NameMode>(getNameMode())
  const setNameModeAndPersist = (m: NameMode) => { setNameModeLocal(m); persistNameMode(m) }
  // #13/#12: debounce search so typing doesn't re-filter/re-sort/re-render
  // charts on every keystroke.
  const debouncedSearch = useDebounce(search, 200)

  // While older sessions are read, what the page asked for goes out of date.
  const reading = useEtlStatus().data?.watcher.doing === 'reading'
  const refetchInterval = reading ? 5_000 : false

  const {
    data: projectsPages,
    isLoading: projectsLoading,
    isError: projectsError,
    refetch: refetchProjects,
    fetchNextPage,
    hasNextPage,
    isFetchingNextPage,
  } = useInfiniteQuery({
    queryKey: ['projects', true],
    refetchInterval,
    queryFn: ({ pageParam }) =>
      getProjects(true, undefined, { limit: PROJECTS_PAGE_SIZE, offset: pageParam }),
    initialPageParam: 0,
    getNextPageParam: (lastPage) => {
      if (!lastPage.has_more) return undefined
      const next = (lastPage.offset ?? 0) + (lastPage.limit ?? PROJECTS_PAGE_SIZE)
      return next < lastPage.total_count ? next : undefined
    },
  })

  // The filter box has to consider EVERY project, not just the pages the
  // table happens to have loaded. Paging keeps first paint bounded (audit
  // #12), but the query below used to run against the loaded slice alone: on
  // a 303-project store, typing a name that sorts onto page 2+ emptied the
  // table with nothing saying that 200 projects were never searched — silent,
  // and indistinguishable from "you have no such project".
  //
  // So the moment a filter is typed we pull the complete list once (~40ms for
  // the full include_stats payload on that store; `getAllProjects` walks pages
  // past the server's 1000-row clamp) and search that. React Query caches it
  // under its own key, so it costs one request per session, not per keystroke,
  // and unfiltered browsing keeps the Load-more flow untouched.
  const searchActive = debouncedSearch.trim().length > 0
  const { data: searchIndex } = useQuery({
    queryKey: ['projects', true, 'all'],
    queryFn: () => getAllProjects(true),
    enabled: searchActive,
    staleTime: 60_000,
  })

  // #50: globalStats now tracks its own loading/error. Previously its state was
  // ignored, so a slow stats fetch flashed 0-value KPI cards and a failed fetch
  // fell through to the "No projects found" empty state (projects === []).
  const {
    data: globalStats,
    isLoading: statsLoading,
    isError: statsError,
    refetch: refetchStats,
  } = useQuery({
    queryKey: ['globalStats'],
    queryFn: getGlobalStats,
    refetchInterval,
  })

  // #25: per-day user-command counts so the Commands KPI windows to the
  // selected date range like Tokens/Cost (which sum their own per-day arrays).
  // Cross-project (no log_path) — this is the global Overview. A failed/empty
  // fetch falls back to the lifetime sum below, so the card never blanks.
  const { data: commandDaily } = useQuery({
    queryKey: ['commandsDaily', 'global'],
    queryFn: () => getCommandsDaily(),
    refetchInterval,
  })

  const isLoading = projectsLoading || statsLoading
  const isError = projectsError || statsError

  const refreshMutation = useMutation({
    mutationFn: () => refreshData(new Date().getTimezoneOffset()),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['projects'] })
      queryClient.invalidateQueries({ queryKey: ['globalStats'] })
    },
  })

  // Flatten the loaded pages into one list — `useMemo` keeps the reference
  // stable across unrelated re-renders so the downstream filter/sort memos
  // actually cache. `totalCount` is the server's true slug count (from the
  // first page), independent of how many pages are currently loaded.
  const projects = useMemo(
    () => projectsPages?.pages.flatMap(p => p.projects) ?? [],
    [projectsPages],
  )
  const totalCount = projectsPages?.pages[0]?.total_count ?? projects.length

  // Rows the table draws from: the loaded pages while browsing, the complete
  // set while a filter is typed. Falls back to the loaded pages for the one
  // render before the index lands, so typing never blanks the table.
  const searchPool = searchActive ? (searchIndex?.projects ?? projects) : projects
  // True while the complete list is still in flight: the rows on screen come
  // from the loaded pages only, so the result set is provisional. The UI says
  // so rather than presenting a partial search as a finished one.
  const searchPending = searchActive && searchIndex == null
  const searchedCount = searchActive ? (searchIndex?.projects.length ?? projects.length) : projects.length

  // Global stats
  const gStats = globalStats as Record<string, unknown> | undefined
  const firstUseDate = gStats?.first_use_date as string | undefined
  const lastUseDate = gStats?.last_use_date as string | undefined

  // Daily data from API
  const allDailyTokens = (gStats?.daily_token_usage as Array<{ date: string; input: number; output: number }>) ?? []
  const allDailyCosts = (gStats?.daily_costs as Array<{ date: string; cost: number; by_model?: Record<string, number> }>) ?? []

  // Available models from API
  const apiModels = (gStats?.models ?? {}) as Record<string, { count: number; cost: number }>
  const availableModels = useMemo(() => {
    const models = Object.keys(apiModels).filter(m => m !== '<synthetic>')
    // sort by cost descending
    models.sort((a, b) => (apiModels[b]?.cost ?? 0) - (apiModels[a]?.cost ?? 0))
    return models
  }, [apiModels])

  // Compact display name for models — delegates to the shared
  // ``formatModelName`` so the chip label matches every other model
  // surface in the dashboard (Compare, Sessions, Messages, etc.).
  const shortModelName = formatModelName

  const projectDisplayName = (p: Project, index: number): string =>
    formatProjectName(p.dir_name, index, nameMode)

  // Filter daily data by date range.
  // #13: cutoff was a fresh `new Date()` every render (via rangeCutoff →
  // daysAgo), so its reference changed each render and defeated the three
  // downstream useMemos below. Memoizing on `dateRange` makes the reference
  // stable so the memos actually cache.
  const cutoff = useMemo(() => rangeCutoff(dateRange), [dateRange])
  const dailyTokens = useMemo(() => {
    const rows = cutoff ? allDailyTokens.filter(d => new Date(d.date) >= cutoff) : allDailyTokens
    // #58: carry a numeric epoch-ms `ts` (local midnight, matching the axis
    // label parsing) so the chart can use a time-scaled X axis — idle days get
    // real horizontal spacing instead of collapsing.
    return rows.map(d => ({ ...d, ts: new Date(`${d.date}T00:00:00`).getTime() }))
  }, [allDailyTokens, cutoff])

  // Filter daily costs by date range AND model. #57: cost is the only metric
  // with a per-model breakdown (`by_model`), so the model filter is applied
  // here and nowhere else — tokens/commands/table have no per-model data.
  const dailyCosts = useMemo(() => {
    let data = allDailyCosts
    if (cutoff) {
      data = data.filter(d => new Date(d.date) >= cutoff)
    }
    if (selectedModel !== 'all') {
      // recalculate cost from by_model data
      return data.map(d => ({
        ...d,
        cost: d.by_model?.[selectedModel] ?? 0,
      }))
    }
    return data
  }, [allDailyCosts, cutoff, selectedModel])

  // Filter the LOADED projects by date range — this feeds the KPI cards.
  const dateFilteredProjects = useMemo(() => withinRange(projects, cutoff), [projects, cutoff])

  // Cache token totals from the global stats (not available per-day)
  const totalCacheRead = (gStats?.total_cache_read_tokens as number) ?? 0
  const totalCacheWrite = (gStats?.total_cache_write_tokens as number) ?? 0

  // Compute stats from filtered daily data — always sum from the visible range
  const filteredStats = useMemo(() => {
    const inputTok = dailyTokens.reduce((s, d) => s + d.input, 0)
    const outputTok = dailyTokens.reduce((s, d) => s + d.output, 0)
    const cost = dailyCosts.reduce((s, d) => s + (d.cost ?? 0), 0)
    // #25: window the Commands count to the selected date range by summing the
    // per-day command series (/api/commands/daily, command_day_mart) over the
    // same cutoff the tokens/cost headline use — so it tracks the window like
    // them. When the per-day series is unavailable (mart not yet backfilled, or
    // a failed fetch) we fall back to the LIFETIME sum of total_commands over
    // the in-range projects so the card never blanks.
    const daily = commandDaily?.daily ?? []
    let cmds: number
    let cmdsWindowed: boolean
    if (daily.length > 0) {
      cmds = daily
        .filter(d => !cutoff || new Date(`${d.date}T00:00:00`) >= cutoff)
        .reduce((s, d) => s + (d.commands ?? 0), 0)
      cmdsWindowed = true
    } else {
      cmds = dateFilteredProjects.reduce((s, p) => s + (p.stats?.total_commands ?? 0), 0)
      cmdsWindowed = false
    }
    // #39: cache tokens are only available as an all-time total (no per-day
    // breakdown), so they NEVER enter the windowed headline. Surfaced as a
    // lifetime note, and only on the "all" preset where window == lifetime.
    const cacheTokens = dateRange === 'all' ? totalCacheRead + totalCacheWrite : 0
    return {
      totalTokens: inputTok + outputTok,
      inputTokens: inputTok,
      outputTokens: outputTok,
      cacheTokens,
      totalCost: cost,
      totalCommands: cmds,
      commandsWindowed: cmdsWindowed,
      // The row list is paged, so `dateFilteredProjects` can only ever count
      // what's loaded. With no cutoff every project is in scope and the server
      // already reported the true folded count — use it, rather than saying
      // "100 projects analyzed" on a 303-project store while the Cached card
      // right next to it reads "0/303".
      projectCount: cutoff ? dateFilteredProjects.length : totalCount,
    }
  }, [dailyTokens, dailyCosts, dateFilteredProjects, dateRange, totalCacheRead, totalCacheWrite, commandDaily, cutoff, totalCount])

  // Search & sort the in-scope pool — the loaded pages while browsing, every
  // project once a filter is typed (#12: memoized so the client-side
  // filter+sort only re-runs when its inputs change, not on every render;
  // search is debounced).
  const filtered = useMemo(() => {
    let result = withinRange(searchPool, cutoff)
    // Trimmed, so a whitespace-only box matches everything (as `searchActive`
    // already assumes) instead of filtering on a literal space.
    const q = debouncedSearch.trim().toLowerCase()
    if (q) {
      result = result.filter(p => p.display_name.toLowerCase().includes(q) || p.dir_name.toLowerCase().includes(q))
    }
    result = [...result].sort((a, b) => {
      let av: number | string
      let bv: number | string
      switch (sortField) {
        case 'display_name': av = a.display_name.toLowerCase(); bv = b.display_name.toLowerCase(); break
        case 'last_modified': av = a.last_modified; bv = b.last_modified; break
        case 'total_cost': av = a.stats?.total_cost ?? 0; bv = b.stats?.total_cost ?? 0; break
        case 'total_commands': av = a.stats?.total_commands ?? 0; bv = b.stats?.total_commands ?? 0; break
        case 'total_size_mb': av = a.total_size_mb; bv = b.total_size_mb; break
        default: av = 0; bv = 0
      }
      if (av < bv) return sortDir === 'asc' ? -1 : 1
      if (av > bv) return sortDir === 'asc' ? 1 : -1
      return 0
    })
    return result
  }, [searchPool, cutoff, debouncedSearch, sortField, sortDir])

  // Pagination — memoized so unrelated re-renders (hover, etc.) don't re-slice.
  // #12: this is full-list client-side paging over the ~276-project payload;
  // true server-side limit/offset is flagged as a backend follow-up.
  const totalPages = useMemo(() => Math.ceil(filtered.length / perPage), [filtered.length, perPage])
  const paged = useMemo(() => filtered.slice((page - 1) * perPage, page * perPage), [filtered, page, perPage])

  useEffect(() => { setPage(1) }, [debouncedSearch, sortField, sortDir, perPage, dateRange])

  const toggleSort = (field: SortField) => {
    if (sortField === field) {
      setSortDir(d => d === 'asc' ? 'desc' : 'asc')
    } else {
      setSortField(field)
      setSortDir('desc')
    }
  }

  const SortIcon = ({ field }: { field: SortField }) => {
    if (sortField !== field) return null
    return sortDir === 'asc'
      ? <IconArrowUp size={12} className="inline ml-0.5" />
      : <IconArrowDown size={12} className="inline ml-0.5" />
  }

  // #50: distinguish loading / error / empty. Both queries must settle before
  // we trust `projects` — a slow globalStats otherwise flashes 0-value cards,
  // and a failed fetch (projects === []) would masquerade as "No projects".
  if (isLoading) return <LoadingSpinner message="Loading projects..." />
  if (isError) {
    return (
      <div className="max-w-7xl mx-auto p-6">
        <div className="flex flex-col items-center justify-center gap-3 p-8 text-center">
          <h3 className="text-gray-700 dark:text-gray-300 font-medium text-sm">Couldn't load dashboard data</h3>
          <p className="text-gray-500 text-xs max-w-sm">
            The projects or global-stats request failed. Make sure the staxtrace server is running, then retry.
          </p>
          <button
            onClick={() => { refetchProjects(); refetchStats() }}
            className="flex items-center gap-1.5 px-3 py-1.5 bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white rounded text-sm border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600"
          >
            <IconRefresh size={14} />
            Retry
          </button>
        </div>
      </div>
    )
  }
  if (projects.length === 0) {
    return (
      <div className="max-w-7xl mx-auto p-6 space-y-6">
        <ReadingBanner />
        {reading ? (
          <EmptyState title="No sessions yet" description="Projects appear here as their sessions are read." />
        ) : (
          <EmptyState
            title="No sessions found"
            description="staxtrace reads the logs that Claude Code, Codex, Cursor, Gemini CLI and other coding agents keep on this computer. Work with one of them and it appears here."
          />
        )}
      </div>
    )
  }

  return (
    <div className="max-w-7xl mx-auto p-6 space-y-6">
      <ReadingBanner />
      {/* Provider/model FilterBar — scopes the entire Overview page to the
          selected providers/models, URL-synced via FiltersProvider so a
          shared link or refresh restores the filter set. Hidden when the
          store has only one provider and no filters are active. */}
      <FilterBar modelOptions={availableModels} />

      {/* Header */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-xl font-bold text-gray-900 dark:text-gray-100">Projects Overview</h1>
          <p className="text-sm text-gray-500 mt-0.5">
            {filteredStats.projectCount} project{filteredStats.projectCount === 1 ? '' : 's'} {dateRange !== 'all' ? `active in last ${dateRange.replace('d', ' days')}` : 'analyzed'}
            {dateRange === 'all' && firstUseDate && (
              <> &middot; since {new Date(firstUseDate).toLocaleDateString(undefined, { month: 'short', year: 'numeric' })}</>
            )}
          </p>
        </div>
        <div className="flex items-center gap-3 flex-wrap">
          {/* Date range presets */}
          <div className="flex items-center bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 overflow-hidden">
            {DATE_PRESETS.map(({ key, label }) => (
              <button
                key={key}
                onClick={() => setDateRange(key)}
                className={`px-3 py-1.5 text-xs font-medium transition-colors ${
                  dateRange === key
                    ? 'bg-indigo-600 text-white'
                    : 'text-gray-600 dark:text-gray-400 hover:text-gray-800 dark:hover:text-gray-200 hover:bg-gray-300 dark:hover:bg-gray-700'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
          {/* The model + provider filters live in <FilterBar/> above. Stripped
              the local 20-chip strip that previously stretched horizontally
              past the viewport — its job is now done by FilterBar, single
              source of truth via useFilters(). */}
          <button
            onClick={() => refreshMutation.mutate()}
            disabled={refreshMutation.isPending}
            className="flex items-center gap-1.5 px-3 py-1.5 bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white rounded text-sm border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600 disabled:opacity-50"
          >
            <IconRefresh size={14} className={refreshMutation.isPending ? 'animate-spin' : ''} />
            Refresh
          </button>
        </div>
      </div>

      {/* Global Stats Cards */}
      <div className="grid grid-cols-2 md:grid-cols-4 gap-4">
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <div className="text-xs text-gray-500 uppercase tracking-wider">Projects</div>
          <div className="text-2xl font-bold text-gray-900 dark:text-gray-100 mt-1">{filteredStats.projectCount}</div>
        </div>
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <div className="text-xs text-gray-500 uppercase tracking-wider">Total Tokens</div>
          <div className="text-2xl font-bold text-gray-900 dark:text-gray-100 mt-1">{formatTokens(filteredStats.totalTokens)}</div>
          <div className="text-[10px] text-gray-500 mt-0.5">
            In: {formatTokens(filteredStats.inputTokens)} / Out: {formatTokens(filteredStats.outputTokens)}
            {filteredStats.cacheTokens > 0 && <> / Cache: {formatTokens(filteredStats.cacheTokens)} (lifetime)</>}
          </div>
          {/* #39: headline is input+output only (cache excluded across all
              presets); #57: tokens have no per-model data, so flag "all models"
              when a model filter is active. */}
          <div className="text-[9px] text-gray-400 dark:text-gray-600 mt-0.5">
            Input + output · {rangeLabel(dateRange, firstUseDate)}{modelFilterLabel ? ' · all models' : ''}
          </div>
        </div>
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <div className="text-xs text-gray-500 uppercase tracking-wider">Est. API Cost</div>
          <div className="text-2xl font-bold text-gray-900 dark:text-gray-100 mt-1">{formatCost(filteredStats.totalCost, currency)}</div>
          {/* #57: cost is the one widget the model filter scopes — show it. */}
          <div className="text-[10px] text-gray-500 mt-0.5">
            {rangeLabel(dateRange, firstUseDate)}{modelFilterLabel ? ` · ${modelFilterLabel}` : ''}
          </div>
          <div className="text-[9px] text-gray-400 dark:text-gray-600 mt-0.5">pay-per-token equivalent</div>
        </div>
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <div className="text-xs text-gray-500 uppercase tracking-wider">Commands</div>
          <div className="text-2xl font-bold text-gray-900 dark:text-gray-100 mt-1">{filteredStats.totalCommands.toLocaleString()}</div>
          {/* #25: windowed when the per-day series is available (command_day_mart),
              else lifetime fallback. #57: no per-model command data — flag "all
              models" when a model filter is active. */}
          <div className="text-[9px] text-gray-400 dark:text-gray-600 mt-0.5">
            {filteredStats.commandsWindowed ? rangeLabel(dateRange, firstUseDate) : 'lifetime'}{modelFilterLabel ? ' · all models' : ''}
          </div>
        </div>
      </div>

      {/* Token Usage Chart — full width */}
      {dailyTokens.length > 0 && (
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <h3 className="text-sm font-medium text-gray-700 dark:text-gray-300 mb-3">
            Token Usage Over Time{modelFilterLabel ? ' · all models' : ''}
          </h3>
          {/* Fixed-height placeholder matches the chart area (height={280}) so
              the recharts chunk streaming in causes no layout shift. */}
          <Suspense fallback={<div className="h-[280px] rounded bg-gray-200/40 dark:bg-gray-800/40 animate-pulse" />}>
            <OverviewTokenChart data={dailyTokens} />
          </Suspense>
        </div>
      )}

      {/* Daily Cost Chart — full width */}
      {dailyCosts.length > 0 && (
        <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-4 border border-gray-200 dark:border-gray-800">
          <h3 className="text-sm font-medium text-gray-700 dark:text-gray-300 mb-3">
            Daily Cost{modelFilterLabel ? ` · ${modelFilterLabel}` : ''}
          </h3>
          {/* Fixed-height placeholder matches the chart area (height={200}) so
              the recharts chunk streaming in causes no layout shift. */}
          <Suspense fallback={<div className="h-[200px] rounded bg-gray-200/40 dark:bg-gray-800/40 animate-pulse" />}>
            <OverviewCostChart data={dailyCosts} currency={currency} />
          </Suspense>
        </div>
      )}

      {/* Search + Per Page */}
      <div className="flex items-center gap-3">
        <div className="relative flex-1 max-w-xs">
          <IconSearch size={14} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-gray-500" />
          <input
            type="text"
            value={search}
            onChange={e => setSearch(e.target.value)}
            placeholder="Filter projects..."
            className="w-full bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-700 rounded pl-8 pr-3 py-1.5 text-sm text-gray-700 dark:text-gray-300 placeholder-gray-500 focus:outline-none focus:border-indigo-500"
          />
        </div>
        {/* Name display mode */}
        <div className="flex items-center bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 overflow-hidden">
          {NAME_MODES.map(({ key, label }) => (
            <button
              key={key}
              onClick={() => setNameModeAndPersist(key)}
              className={`px-2.5 py-1.5 text-xs font-medium transition-colors ${
                nameMode === key
                  ? 'bg-violet-600 text-white'
                  : 'text-gray-600 dark:text-gray-400 hover:text-gray-800 dark:hover:text-gray-200 hover:bg-gray-300 dark:hover:bg-gray-700'
              }`}
            >
              {label}
            </button>
          ))}
        </div>
        <select
          value={perPage}
          onChange={e => setPerPage(Number(e.target.value))}
          className="bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-700 rounded px-2 py-1.5 text-sm text-gray-700 dark:text-gray-300"
        >
          <option value={10}>10</option>
          <option value={20}>20</option>
          <option value={50}>50</option>
          <option value={100}>100</option>
        </select>
      </div>

      {/* #38: the date range filters which projects are LISTED (by last
          activity); the per-project figures in each row are lifetime totals,
          not windowed — spelled out so the windowed KPI headline above and the
          all-time table below don't read as the same scope. */}
      <p className="text-xs text-gray-500">
        Per-project values below are lifetime totals; the date range filters which projects appear (by last activity)
        {modelFilterLabel ? <> · the <span className="font-medium">{modelFilterLabel}</span> model filter applies to cost only</> : null}.
        {/* The filter runs over every project, not just the loaded pages — say
            which, so a partial (still-loading) result set is never mistaken
            for a finished search. */}
        {searchActive && (
          searchPending
            ? <> · searching all {totalCount} projects…</>
            : <> · filter searched all {searchedCount} projects</>
        )}
      </p>

      {/* Projects Table */}
      <div className="bg-gray-100/50 dark:bg-gray-800/30 rounded-lg border border-gray-200 dark:border-gray-800 overflow-hidden">
        <div className="overflow-x-auto">
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b border-gray-200 dark:border-gray-800 text-gray-600 dark:text-gray-400 text-xs uppercase tracking-wider">
                <th className="text-left px-4 py-3 cursor-pointer hover:text-gray-800 dark:hover:text-gray-200" onClick={() => toggleSort('display_name')}>
                  Project <SortIcon field="display_name" />
                </th>
                <th className="text-left px-4 py-3 cursor-pointer hover:text-gray-800 dark:hover:text-gray-200" onClick={() => toggleSort('last_modified')}>
                  Last Active <SortIcon field="last_modified" />
                </th>
                <th className="text-right px-4 py-3">Span</th>
                <th className="text-right px-4 py-3 cursor-pointer hover:text-gray-800 dark:hover:text-gray-200" onClick={() => toggleSort('total_commands')}>
                  Commands <SortIcon field="total_commands" />
                </th>
                <th className="text-right px-4 py-3">Tokens</th>
                <th className="text-right px-4 py-3">Steps/Cmd</th>
                <th className="text-right px-4 py-3 cursor-pointer hover:text-gray-800 dark:hover:text-gray-200" onClick={() => toggleSort('total_cost')}>
                  Est. Cost <SortIcon field="total_cost" />
                </th>
                <th className="text-right px-4 py-3 cursor-pointer hover:text-gray-800 dark:hover:text-gray-200" onClick={() => toggleSort('total_size_mb')}>
                  Size <SortIcon field="total_size_mb" />
                </th>
              </tr>
            </thead>
            <tbody>
              {/* An empty result set used to render as an empty table — no
                  row, no message, nothing to distinguish "no match" from "the
                  page hasn't loaded". Name the reason instead. */}
              {paged.length === 0 && (
                <tr>
                  <td colSpan={8} className="px-4 py-8 text-center text-sm text-gray-500">
                    {searchPending
                      ? <>Searching all {totalCount} projects…</>
                      : searchActive
                        ? <>No projects match “{debouncedSearch.trim()}”{dateRange !== 'all' ? <> in the last {dateRange.replace('d', ' days')}</> : null}.</>
                        : dateRange !== 'all'
                          ? <>No projects active in the last {dateRange.replace('d', ' days')}.</>
                          : <>No projects to show.</>}
                  </td>
                </tr>
              )}
              {paged.map((p: Project, idx: number) => {
                const totalTok = (p.stats?.total_input_tokens ?? 0) + (p.stats?.total_output_tokens ?? 0)
                return (
                  <tr
                    key={p.dir_name}
                    onClick={() => navigate(`/project/${encodeURIComponent(p.dir_name)}`)}
                    className="border-b border-gray-200/50 dark:border-gray-800/50 hover:bg-gray-100/70 dark:hover:bg-gray-800/50 cursor-pointer"
                  >
                    <td className="px-4 py-3">
                      <div className="flex items-center gap-1.5 flex-wrap">
                        <span className="text-gray-800 dark:text-gray-200 font-medium">{projectDisplayName(p, (page - 1) * perPage + idx)}</span>
                        {/* Multi-provider polish: spec.md §6 Step 5 — provider chip on each project card. */}
                        {(p.provider ?? '').split(',').filter(Boolean).map((prov) => (
                          <ProviderChip key={prov} provider={prov.trim()} />
                        ))}
                        {!p.provider && <ProviderChip provider={undefined} />}
                      </div>
                      <div className="text-xs text-gray-500">{p.file_count} sessions</div>
                    </td>
                    <td className="px-4 py-3 text-gray-600 dark:text-gray-400 text-xs">
                      {formatDate(p.last_modified)}
                    </td>
                    <td className="px-4 py-3 text-right text-gray-500 text-xs">
                      {formatDuration(p.stats?.first_message_date ?? undefined, p.stats?.last_message_date ?? undefined)}
                    </td>
                    <td className="px-4 py-3 text-right text-gray-700 dark:text-gray-300">{p.stats?.total_commands?.toLocaleString() ?? '-'}</td>
                    <td className="px-4 py-3 text-right text-gray-600 dark:text-gray-400">
                      <div>{totalTok > 0 ? formatTokens(totalTok) : '-'}</div>
                      {totalTok > 0 && (
                        <div className="text-[10px] text-gray-400 dark:text-gray-600">
                          {formatTokens(p.stats?.total_input_tokens ?? 0)} in / {formatTokens(p.stats?.total_output_tokens ?? 0)} out
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-3 text-right text-gray-600 dark:text-gray-400">
                      {p.stats?.avg_steps_per_command ? p.stats.avg_steps_per_command.toFixed(1) : '-'}
                    </td>
                    <td className="px-4 py-3 text-right text-gray-700 dark:text-gray-300">
                      <div>{p.stats?.total_cost != null ? formatCost(p.stats.total_cost, currency) : '-'}</div>
                      {!!p.worktree_count && (
                        <div className="text-[10px] text-gray-400 dark:text-gray-600">
                          + {formatCost(p.worktree_cost ?? 0, currency)} in {p.worktree_count} worktree{p.worktree_count === 1 ? '' : 's'}
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-3 text-right text-gray-600 dark:text-gray-400">
                      {p.total_size_mb.toFixed(1)} MB
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      </div>

      {/* Audit #12: server-side "Load more" — appends the next page of projects
          to the loaded set. Absent once everything is loaded, so stores with
          <= one page never see it (UX identical). The client-side Prev/Next
          below pages through whatever is currently loaded. Hidden while a
          filter is typed: those rows already come from the complete project
          set, so "100 of 303 loaded" would misdescribe what's on screen. */}
      {hasNextPage && !searchActive && (
        <div className="flex items-center justify-center gap-3 text-sm text-gray-600 dark:text-gray-400">
          <span>{projects.length} of {totalCount} projects loaded</span>
          <button
            onClick={() => fetchNextPage()}
            disabled={isFetchingNextPage}
            className="px-3 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600 disabled:opacity-50"
          >
            {isFetchingNextPage ? 'Loading…' : 'Load more'}
          </button>
        </div>
      )}

      {/* Pagination */}
      {totalPages > 1 && (
        <div className="flex items-center justify-between text-sm text-gray-600 dark:text-gray-400">
          <span>
            Showing {(page - 1) * perPage + 1}-{Math.min(page * perPage, filtered.length)} of {filtered.length}
          </span>
          <div className="flex items-center gap-2">
            <button
              onClick={() => setPage(p => Math.max(1, p - 1))}
              disabled={page <= 1}
              className="px-3 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600 disabled:opacity-50"
            >
              Prev
            </button>
            <span>Page {page} of {totalPages}</span>
            <button
              onClick={() => setPage(p => Math.min(totalPages, p + 1))}
              disabled={page >= totalPages}
              className="px-3 py-1 bg-white dark:bg-gray-800 rounded border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600 disabled:opacity-50"
            >
              Next
            </button>
          </div>
        </div>
      )}
    </div>
  )
}
