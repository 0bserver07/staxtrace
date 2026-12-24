import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from 'react'
import { useParams } from 'react-router-dom'
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { IconRefresh } from '@tabler/icons-react'
import { setProjectByDir, getDashboardData, refreshData } from '../services/api'
import { formatDateRange } from '../services/format'
import { formatProjectName, getNameMode } from '../services/nameMode'
import {
  NAV_EVENT,
  getTabFromURL,
  getParam,
  clearParam,
  setTab as navSetTab,
} from '../services/navigation'
import LoadingSpinner from '../components/common/LoadingSpinner'
import EmptyState from '../components/common/EmptyState'
import ErrorBoundary from '../components/common/ErrorBoundary'
import ExportButton from '../components/common/ExportButton'
import FilterBar from '../components/common/FilterBar'
import { Breadcrumb, BackButton } from '../components/common/Breadcrumb'
import { useFilters } from '../services/filters'
// Tab bodies are code-split: each is fetched on first visit rather than
// bundled into the dashboard entry chunk. They render one-at-a-time behind a
// single <Suspense> below (only the active tab is mounted, so a shared
// boundary is safe). All are default exports, so lazy() needs no .then shim.
const OverviewTab = lazy(() => import('../components/dashboard/OverviewTab'))
const CommandsTab = lazy(() => import('../components/dashboard/CommandsTab'))
const MessagesTab = lazy(() => import('../components/dashboard/MessagesTab'))
const SearchTab = lazy(() => import('../components/dashboard/SearchTab'))
const QATab = lazy(() => import('../components/dashboard/QATab'))
const BookmarksTab = lazy(() => import('../components/dashboard/BookmarksTab'))
const TagsTab = lazy(() => import('../components/dashboard/TagsTab'))
const SessionsTab = lazy(() => import('../components/dashboard/SessionsTab'))
const AgentsTab = lazy(() => import('../components/dashboard/AgentsTab'))
const PlaybackTab = lazy(() => import('../components/dashboard/PlaybackTab'))
const ContextReplayTab = lazy(() => import('../components/dashboard/ContextReplayTab'))
const CostTab = lazy(() => import('../components/dashboard/CostTab'))
const BudgetsTab = lazy(() => import('../components/dashboard/BudgetsTab'))
const CompareTab = lazy(() => import('../components/dashboard/CompareTab'))
const YieldTab = lazy(() => import('../components/dashboard/YieldTab'))
const ForksTab = lazy(() => import('../components/dashboard/ForksTab'))
const CodingHealthTab = lazy(() => import('../components/dashboard/CodingHealthTab'))
const WorktreesTab = lazy(() => import('../components/dashboard/WorktreesTab'))
const DevicesTab = lazy(() => import('../components/dashboard/DevicesTab'))
import {
  useBetaFeatures,
  BETA_ENABLED_KEY,
  DEFAULT_BETA_ENABLED,
} from '../hooks/useBetaFeatures'
import BetaBadge from '../components/common/BetaBadge'
// Tab catalogue lives in its own module so Settings can consume the exact same
// list without coupling the two (lazy-loaded) route bundles together. `isBeta`
// is what the beta-features toggle gates.
import { TABS } from '../config/dashboardTabs'

type TabId = typeof TABS[number]['id']

const TAB_IDS = TABS.map(t => t.id) as readonly string[]

function isValidTab(value: string | null): value is TabId {
  return !!value && TAB_IDS.includes(value)
}

function resolveInitialTab(): TabId {
  const fromUrl = getTabFromURL()
  return isValidTab(fromUrl) ? fromUrl : 'overview'
}

/**
 * Pick the top-N model ids from `stats.models` (sorted by count desc) to
 * surface as filter chips. Models the user already has filtered are
 * preserved by FilterBar itself, so this list only needs to cover the
 * "common" suggestions.
 */
function extractModelOptions(models: Record<string, { count?: number }> | undefined): string[] {
  if (!models) return []
  const entries = Object.entries(models)
    .filter(([k]) => k !== '<synthetic>' && k.toLowerCase() !== 'unknown')
    .map(([k, v]) => ({ model: k, count: typeof v?.count === 'number' ? v.count : 0 }))
  entries.sort((a, b) => b.count - a.count)
  return entries.slice(0, 6).map(e => e.model)
}

export default function ProjectDashboard() {
  const { name } = useParams<{ name: string }>()
  const queryClient = useQueryClient()
  const { filters } = useFilters()

  // Initial tab comes from `?tab=` if present and valid.
  const [activeTab, setActiveTab] = useState<TabId>(resolveInitialTab)
  // `urlTick` bumps whenever the URL changes via NAV_EVENT or popstate so
  // children that read URL params (Search query, etc.) re-render in step.
  const [urlTick, setUrlTick] = useState(0)

  // Beta-features toggle + per-tab overrides from localStorage.
  // Filter TABS once per render so the tab bar and the fallback logic agree.
  const { isTabVisible, betaEnabled, setBetaEnabled } = useBetaFeatures()
  const visibleTabs = useMemo(
    () => TABS.filter(t => isTabVisible(t.id, t.isBeta ?? false)),
    [isTabVisible],
  )

  // Re-sync the beta toggle when it changes in another tab/window. The
  // `storage` event only fires cross-document, so within this document a
  // Settings → Dashboard navigation already remounts and re-reads; this keeps
  // an *already-open* dashboard in step. (Ideally this lives in
  // useBetaFeatures so per-tab overrides sync too — flagged as a follow-up
  // since that hook is outside this change's scope.)
  useEffect(() => {
    if (typeof window === 'undefined') return
    const onStorage = (e: StorageEvent) => {
      if (e.key !== null && e.key !== BETA_ENABLED_KEY) return
      let next = DEFAULT_BETA_ENABLED
      try {
        const raw = window.localStorage.getItem(BETA_ENABLED_KEY)
        if (raw !== null) {
          const parsed = JSON.parse(raw)
          if (typeof parsed === 'boolean') next = parsed
        }
      } catch {
        /* malformed/unavailable storage — keep the default */
      }
      if (next !== betaEnabled) setBetaEnabled(next)
    }
    window.addEventListener('storage', onStorage)
    return () => window.removeEventListener('storage', onStorage)
  }, [betaEnabled, setBetaEnabled])

  // If the current tab was hidden (user toggled beta off or added a "hidden"
  // override), fall back to 'overview' so the content area isn't blank.
  useEffect(() => {
    if (!visibleTabs.some(t => t.id === activeTab)) {
      setActiveTab('overview')
    }
  }, [visibleTabs, activeTab])

  // Set project on backend
  const { isLoading: settingProject, error: setError } = useQuery({
    queryKey: ['setProject', name],
    queryFn: () => setProjectByDir(name!),
    enabled: !!name,
    staleTime: 60_000,
  })

  // Load dashboard data — include the active filter set in the query key so
  // toggling a provider/model chip triggers a refetch (and avoids React
  // Query serving stale, unfiltered data).
  const {
    data: dashboardData,
    isLoading: loadingData,
    isFetching: fetchingData,
    error: dataError,
  } = useQuery({
    queryKey: ['dashboardData', name, filters.providers, filters.models],
    queryFn: () => getDashboardData(new Date().getTimezoneOffset(), {
      providers: filters.providers,
      models: filters.models,
    }),
    enabled: !!name && !settingProject,
    // Keep the previously-loaded dashboard on screen while a filter change
    // refetches. Without this, the query-key change dropped `data` to
    // undefined, the full-screen spinner took over, and the whole tab subtree
    // (active tab included) unmounted/remounted on every chip toggle.
    // Scoped to the SAME project: on a project switch the name in the key
    // changes, so we return undefined and the first-load spinner shows instead
    // of briefly flashing the old project's numbers under the new header.
    // `loadingData` (isLoading) is then true only on first load; the inline
    // indicator covers same-project background refetches.
    placeholderData: (prev, prevQuery) =>
      prevQuery?.queryKey?.[1] === name ? prev : undefined,
  })

  const refreshMutation = useMutation({
    mutationFn: () => refreshData(new Date().getTimezoneOffset()),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['dashboardData', name] })
    },
  })

  // User clicked a tab in the bar: swap state + rewrite URL via
  // `history.replaceState` so other params (session=, interaction=, q=)
  // are preserved and we don't pollute the back/forward stack.
  const handleTabChange = useCallback((tab: TabId) => {
    setActiveTab(tab)
    if (typeof window === 'undefined') return
    const url = new URL(window.location.href)
    url.searchParams.set('tab', tab)
    const next = `${url.pathname}${url.search}${url.hash}`
    const current = `${window.location.pathname}${window.location.search}${window.location.hash}`
    if (next !== current) {
      window.history.replaceState({}, '', next)
    }
  }, [])

  // Programmatic API for child components / external callers that prefer
  // the navigation service. Keeps `activeTab` in sync if the listeners
  // somehow miss the round-trip event.
  const switchTabProgrammatically = useCallback(
    (tab: TabId, extra?: Record<string, string>) => {
      setActiveTab(tab)
      navSetTab(tab, extra)
    },
    [],
  )
  // Surface on window for ad-hoc cross-tab triggers (debug + e2e hooks).
  useEffect(() => {
    if (typeof window === 'undefined') return
    ;(window as unknown as { __suSwitchTab?: typeof switchTabProgrammatically }).__suSwitchTab =
      switchTabProgrammatically
    return () => {
      delete (window as unknown as { __suSwitchTab?: typeof switchTabProgrammatically }).__suSwitchTab
    }
  }, [switchTabProgrammatically])

  // Listen to NAV_EVENT (fired by openInteraction / openSession / setTab in
  // ../services/navigation) and to the browser's popstate so back/forward
  // and deep-link nav both update the active tab without a full reload.
  useEffect(() => {
    if (typeof window === 'undefined') return
    const sync = () => {
      const next = getTabFromURL()
      if (isValidTab(next)) {
        setActiveTab(prev => (prev === next ? prev : next))
      }
      setUrlTick(t => t + 1)
    }
    window.addEventListener(NAV_EVENT, sync as EventListener)
    window.addEventListener('popstate', sync)
    return () => {
      window.removeEventListener(NAV_EVENT, sync as EventListener)
      window.removeEventListener('popstate', sync)
    }
  }, [])

  const displayName = name ? formatProjectName(name, undefined, getNameMode()) : ''

  // Full-screen spinner is gated to the first load only: `loadingData`
  // (isLoading) is false once we have data to keep on screen during refetch.
  if (settingProject || loadingData) return <LoadingSpinner message={`Loading ${displayName}...`} />
  // Only blank to the error screen when there's nothing to show. A failed
  // background refetch (data still present) surfaces as an inline pill below.
  if (setError || (dataError && !dashboardData)) {
    const err = setError || dataError
    return (
      <div className="p-6">
        <div className="bg-red-50 dark:bg-red-900/20 border border-red-300 dark:border-red-800 rounded-lg p-4 text-red-700 dark:text-red-400 text-sm">
          Failed to load project: {err instanceof Error ? err.message : 'Unknown error'}
        </div>
      </div>
    )
  }
  if (!dashboardData) return <EmptyState title="No data" description="No dashboard data available" />

  const stats = dashboardData.statistics
  // Re-read on every render so URL changes captured via `urlTick` propagate.
  void urlTick
  const initialSearchQuery = getParam('q') ?? ''

  // Deep-link awareness: when ?session= or ?interaction= is active, surface a
  // breadcrumb (with BackButton) between the tab bar and the tab content.
  // Clicking the tab segment clears the deep-link params and returns the user
  // to the bare tab; keeps the tab bar as the primary nav, avoids clutter
  // when no detail view is active.
  const activeSessionParam = getParam('session')
  const activeInteractionParam = getParam('interaction')
  const activeTabLabel = TABS.find(t => t.id === activeTab)?.label ?? activeTab
  let breadcrumbTrail: Array<{ label: string; onClick?: () => void }> | null = null
  if (activeSessionParam) {
    breadcrumbTrail = [
      { label: activeTabLabel, onClick: () => clearParam('session') },
      { label: `Session · ${activeSessionParam}` },
    ]
  } else if (activeInteractionParam) {
    breadcrumbTrail = [
      { label: activeTabLabel, onClick: () => clearParam('interaction') },
      { label: `Interaction · ${activeInteractionParam}` },
    ]
  }

  return (
    <div className="max-w-7xl mx-auto px-6 py-4 space-y-4">
      {/* Dashboard Header */}
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-lg font-bold text-gray-900 dark:text-gray-100">{displayName}</h1>
          {stats?.overview?.date_range && (
            <p className="text-xs text-gray-500">
              {formatDateRange(stats.overview.date_range.start, stats.overview.date_range.end)}
            </p>
          )}
        </div>
        <div className="flex items-center gap-2">
          {/* Inline refetch indicator — replaces the old full-screen spinner
              when a filter change refetches in the background (#9). */}
          {fetchingData && !loadingData && (
            <span
              className="flex items-center gap-1.5 text-xs text-gray-500"
              aria-live="polite"
            >
              <IconRefresh size={12} className="animate-spin" />
              Updating…
            </span>
          )}
          {dataError && dashboardData && (
            <span className="text-xs text-red-600 dark:text-red-400" role="status">
              Refresh failed
            </span>
          )}
          {dashboardData.is_reindexing && (
            <span className="text-xs text-yellow-700 dark:text-yellow-400 bg-yellow-50 dark:bg-yellow-900/20 px-2 py-1 rounded">Reindexing...</span>
          )}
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

      {/* Tab Bar — the tabs wrap, so none is out of sight; the Export button
          stays to the right so it's reachable from any tab. */}
      <div className="border-b border-gray-200 dark:border-gray-800 flex items-end justify-between gap-3">
        <nav className="flex flex-wrap -mb-px flex-1 min-w-0" data-testid="dashboard-tabs">
          {visibleTabs.map(tab => {
            const Icon = tab.icon
            return (
              <button
                key={tab.id}
                onClick={() => handleTabChange(tab.id)}
                data-tab={tab.id}
                className={`flex items-center gap-1.5 px-3 py-1.5 text-sm font-medium whitespace-nowrap border-b-2 ${
                  activeTab === tab.id
                    ? 'text-indigo-400 border-indigo-400'
                    : 'text-gray-600 dark:text-gray-400 border-transparent hover:text-gray-800 dark:hover:text-gray-200 hover:border-gray-400 dark:hover:border-gray-600'
                }`}
              >
                <Icon size={14} />
                {tab.label}
                {tab.isBeta === true && <BetaBadge className="ml-1.5" />}
              </button>
            )
          })}
        </nav>
        <div className="pb-1.5 flex-shrink-0">
          <ExportButton tab={activeTab} />
        </div>
      </div>

      {/* FilterBar — provider/model multi-select. Sits between the tab
          strip and the tab content so the user always sees what they've
          scoped to. State is URL-synced via FiltersProvider, so a refresh
          or shared link restores filter state. The bar self-hides when the
          project has nothing to choose from. */}
      <FilterBar
        providers={dashboardData.providers}
        modelOptions={extractModelOptions(stats?.models)}
      />

      {/* Breadcrumb strip — shown only when a deep-link param is active, to
          avoid clutter on the main tab views. */}
      {breadcrumbTrail && (
        <div className="flex items-center gap-3">
          <BackButton />
          <Breadcrumb trail={breadcrumbTrail} />
        </div>
      )}

      {/* Tab Content — each tab body is a lazy chunk (see imports above).
          Only the active tab is rendered, so a single Suspense boundary
          covers the switch: it shows the spinner while that tab's chunk is
          fetched on first visit, then the browser caches it for subsequent
          switches. Tab state already resets on switch (conditional render),
          so lazy loading changes nothing about the existing UX beyond the
          one-time fetch. */}
      {/* `aria-busy` + dim signal a background refetch without unmounting the
          tab. The ErrorBoundary is keyed by `activeTab` so a render error in
          one tab shows a scoped fallback (not a blank window) and switching
          tabs resets it (#49). */}
      <div
        aria-busy={fetchingData && !loadingData}
        className={`transition-opacity duration-200 ${
          fetchingData && !loadingData ? 'opacity-60' : ''
        }`}
      >
        <ErrorBoundary key={activeTab}>
          <Suspense fallback={<LoadingSpinner size="md" message="Loading..." />}>
            {activeTab === 'overview' &&
              (dashboardData.filtered ? (
                <EmptyState
                  title="Not with the chosen agent"
                  description="This project has sessions of other agents only. Clear the agent filter to see them."
                />
              ) : (
                <OverviewTab stats={stats} projectSlug={name} />
              ))}
            {activeTab === 'cost' && <CostTab stats={stats} />}
            {activeTab === 'budgets' && <BudgetsTab />}
            {activeTab === 'compare' && <CompareTab projectName={name!} />}
            {activeTab === 'yield' && <YieldTab projectName={name!} />}
            {activeTab === 'forks' && <ForksTab projectName={name!} />}
            {activeTab === 'health' && <CodingHealthTab projectName={name!} />}
            {activeTab === 'worktrees' && <WorktreesTab projectName={name!} />}
            {activeTab === 'devices' && <DevicesTab projectName={name!} />}
            {activeTab === 'commands' && <CommandsTab projectName={name!} />}
            {activeTab === 'messages' && <MessagesTab projectName={name!} providers={dashboardData.providers} />}
            {activeTab === 'search' && <SearchTab projectName={name!} initialQuery={initialSearchQuery} />}
            {activeTab === 'qa' && <QATab projectName={name!} />}
            {activeTab === 'bookmarks' && <BookmarksTab />}
            {activeTab === 'tags' && <TagsTab />}
            {activeTab === 'sessions' && <SessionsTab projectName={name!} />}
            {activeTab === 'agents' && <AgentsTab projectName={name!} />}
            {activeTab === 'playback' && <PlaybackTab projectName={name!} />}
            {activeTab === 'contextreplay' && <ContextReplayTab projectName={name!} />}
          </Suspense>
        </ErrorBoundary>
      </div>
    </div>
  )
}
