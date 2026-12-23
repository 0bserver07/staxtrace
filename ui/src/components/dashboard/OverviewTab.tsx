import { useCallback, useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  IconMessages,
  IconRobot,
  IconTool,
  IconAlertTriangle,
} from '@tabler/icons-react'
import type { DashboardStats } from '../../types/api'
import StatsCards from '../analytics/StatsCards'
import TokenUsageChart from '../charts/TokenUsageChart'
import DailyCostChart from '../charts/DailyCostChart'
import ModelDistributionChart from '../charts/ModelDistributionChart'
import HourlyPatternChart from '../charts/HourlyPatternChart'
import ErrorDistributionChart from '../charts/ErrorDistributionChart'
import ToolUsageBarChart from '../charts/ToolUsageBarChart'
import CommandToolDistChart from '../charts/CommandToolDistChart'
import InterruptionRateChart from '../charts/InterruptionRateChart'
import ErrorRateChart from '../charts/ErrorRateChart'
import TrendDeltaStrip from '../cost/TrendDeltaStrip'
import CacheRoiCard from '../cost/CacheRoiCard'
import TokenCompositionDonut from '../cost/TokenCompositionDonut'
import PlanBudgetCard from './PlanBudgetCard'
import OptimizeFindingsPanel from './OptimizeFindingsPanel'
import CostAnomaliesPanel from './CostAnomaliesPanel'
import { setTab } from '../../services/navigation'

interface OverviewTabProps {
  stats: DashboardStats
  /** The project page passes its slug so per-project cards scope to it. */
  projectSlug?: string
}

// #60: count formatting comes from the shared services/format module — this
// tab used to carry its own formatNumber clone (2-decimal `M` variant).
import { formatNumber } from '../../services/format'
import { getProjectStats, getToolDistribution } from '../../services/api'
import { useFilters } from '../../services/filters'

// Hoisted so the (memoised) chart children receive the same empty object every
// render — `?? {}` would defeat React.memo on every parent re-render (#8).
const EMPTY_RECORD: Record<string, never> = {}

interface MiniStatCardProps {
  icon: React.ReactNode
  label: string
  value: string
  color?: string
}

function MiniStatCard({ icon, label, value, color = 'text-gray-600 dark:text-gray-400' }: MiniStatCardProps) {
  return (
    <div className="bg-gray-100/70 dark:bg-gray-800/50 rounded-lg p-3 border border-gray-200 dark:border-gray-800">
      <div className="flex items-center gap-1.5 mb-1">
        <span className={color}>{icon}</span>
        <span className="text-[10px] text-gray-500 uppercase tracking-wider">{label}</span>
      </div>
      <div className="text-lg font-bold text-gray-900 dark:text-gray-100">{value}</div>
    </div>
  )
}

export default function OverviewTab({ stats, projectSlug }: OverviewTabProps) {
  const { filters } = useFilters()
  // Reading the whole project takes seconds on a large one, so what only that
  // can tell comes after the rest is on screen.
  const { data: full, isError: fullFailed } = useQuery({
    queryKey: ['projectStats', projectSlug, filters.providers],
    queryFn: () => getProjectStats({ providers: filters.providers }),
    staleTime: 30_000,
  })
  const fullMessage = full ? undefined : fullFailed ? 'Could not be read' : 'Reading the project…'
  const { data: distribution } = useQuery({
    queryKey: ['toolDistribution', projectSlug, filters.providers, filters.models],
    queryFn: () => getToolDistribution({ providers: filters.providers, models: filters.models }),
    staleTime: 30_000,
  })
  const toolCountDist = distribution?.tool_count_distribution ?? EMPTY_RECORD

  // §C22 trend strip click → Cost tab. Memoised so the strip (and the rest of
  // the memoised children) aren't handed a fresh closure every render (#8).
  const handleTrendTileClick = useCallback(() => {
    setTab('cost', { range: '7d' })
  }, [])

  // Memoised so TokenCompositionDonut's `totals` prop stays referentially
  // stable across unrelated re-renders (#8).
  const tokenTotals = useMemo(
    () => stats.overview?.total_tokens ?? { input: 0, output: 0, cache_read: 0, cache_creation: 0 },
    [stats.overview],
  )

  if (!stats?.overview) return null

  const dateRange = stats.overview.date_range ?? { start: '', end: '' }
  const messageTypes = stats.overview.message_types ?? {}

  const assistantMessages = messageTypes['assistant'] ?? 0
  // One reply can call several tools, so the messages with a call are fewer.
  const toolCalls = Object.values(stats.tools?.usage_counts ?? {}).reduce((sum, calls) => sum + calls, 0)

  return (
    <div className="space-y-6">
      {/* Plan budget — v0.6.0. Renders only when a plan is configured;
          self-hides when /api/plan returns nulls so Overview stays clean
          for users who haven't set one. Place above the trend strip so the
          "am I over budget?" answer is the first thing visible. */}
      <PlanBudgetCard />

      {/* Trend delta strip — full-width top banner (spec §2.4 / C22) */}
      <TrendDeltaStrip
        trends={full?.trends}
        emptyMessage={fullMessage}
        endDate={dateRange.end || undefined}
        onTileClick={handleTrendTileClick}
      />

      {/* Primary stats from existing StatsCards component */}
      <StatsCards stats={stats} toolUse={full?.user_interactions} toolUseMessage={fullMessage} />

      {/* Optimize findings — v0.6.0. Self-hides when /api/optimize returns
          zero patterns so we don't surface noise on a healthy install. */}
      <OptimizeFindingsPanel projectSlug={projectSlug} />

      {/* Cost anomalies — audit #7. Statistical outlier days/sessions from the
          same /api/optimize payload. Self-hides when there are no outliers. */}
      <CostAnomaliesPanel projectSlug={projectSlug} />

      {/* Cache ROI + Token composition share a row on wide screens so the
          donut doesn't stretch to a full-width band on its own. */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        <CacheRoiCard cache={stats.cache} dailyStats={stats.daily_stats} />
        <TokenCompositionDonut totals={tokenTotals} />
      </div>

      <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
        <MiniStatCard
          icon={<IconMessages size={14} />}
          label="Sessions"
          value={formatNumber(stats.overview.total_sessions ?? 0)}
          color="text-indigo-400"
        />
        <MiniStatCard
          icon={<IconRobot size={14} />}
          label="Model Replies"
          value={formatNumber(assistantMessages)}
          color="text-emerald-400"
        />
        <MiniStatCard
          icon={<IconTool size={14} />}
          label="Tool Calls"
          value={formatNumber(toolCalls)}
          color="text-amber-400"
        />
        <MiniStatCard
          icon={<IconAlertTriangle size={14} />}
          label="Errors"
          value={formatNumber(stats.errors?.total ?? 0)}
          color="text-red-400"
        />
      </div>

      {/* Charts section - 2 column grid.
          #18: ToolUsageChart was rendered right beside ToolUsageBarChart on
          the same `usage_counts` dataset — dropped the duplicate, kept the bar.
          #53: a second "Error Categories" panel (ErrorCategoryChart pie) showed
          the identical `by_category` field — dropped it. */}
      <div className="grid grid-cols-1 xl:grid-cols-2 gap-6">
        <TokenUsageChart dailyStats={stats.daily_stats ?? EMPTY_RECORD} />
        <DailyCostChart dailyStats={stats.daily_stats ?? EMPTY_RECORD} />
        <ToolUsageBarChart toolStats={stats.tools?.usage_counts ?? EMPTY_RECORD} />
        <ModelDistributionChart modelStats={stats.models ?? EMPTY_RECORD} />
        <HourlyPatternChart hourlyPattern={full?.hourly_pattern} emptyMessage={fullMessage} />
        <CommandToolDistChart toolCountDist={toolCountDist} />
        <InterruptionRateChart dailyStats={full?.daily_stats} emptyMessage={fullMessage} />
        <ErrorDistributionChart errorCategories={stats.errors?.by_category ?? EMPTY_RECORD} />
        <ErrorRateChart dailyStats={full?.daily_stats} emptyMessage={fullMessage} />
      </div>
    </div>
  )
}
