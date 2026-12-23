import {
  IconMessageCircle,
  IconCurrencyDollar,
  IconTerminal2,
  IconHash,
  IconHandStop,
  IconRoute,
  IconTool,
  IconDatabase,
} from '@tabler/icons-react'
import type { DashboardStats, ToolUseStats } from '../../types/api'
import { formatCost, formatDateRange, formatNumber, formatModelName } from '../../services/format'
import { useCurrency } from '../../services/currency'

interface StatsCardsProps {
  stats: DashboardStats
  /** Takes a reading of the whole project, so it comes later. */
  toolUse?: ToolUseStats
  /** Said while `toolUse` isn't there. */
  toolUseMessage?: string
}

function formatPercent(value: number | null | undefined): string {
  if (!Number.isFinite(value)) return '0.0%'
  return `${(value as number).toFixed(1)}%`
}

interface StatCardProps {
  icon: React.ReactNode
  label: string
  value: string
  sublabel?: string
}

function StatCard({ icon, label, value, sublabel }: StatCardProps) {
  return (
    <div className="bg-white dark:bg-gray-800 rounded-lg p-4">
      <div className="flex items-center gap-2 mb-2">
        <span className="text-gray-600 dark:text-gray-400">{icon}</span>
        <span className="text-xs text-gray-600 dark:text-gray-400 uppercase tracking-wider">{label}</span>
      </div>
      <div className="text-2xl font-bold text-gray-900 dark:text-gray-100">{value}</div>
      {sublabel && <div className="text-xs text-gray-500 mt-1">{sublabel}</div>}
    </div>
  )
}

export default function StatsCards({ stats, toolUse, toolUseMessage }: StatsCardsProps) {
  const { currency } = useCurrency()
  if (!stats?.overview) return null

  const tokens = stats.overview.total_tokens ?? { input: 0, output: 0, cache_read: 0, cache_creation: 0 }
  const totalTokens = tokens.input + tokens.output + tokens.cache_read + tokens.cache_creation
  const interactions = stats.user_interactions
  const commands = interactions?.user_commands_analyzed ?? 0
  const steps = interactions?.total_assistant_steps ?? 0
  const dateRange = stats.overview.date_range ?? { start: '', end: '' }
  const modelsCount = stats.models ? Object.keys(stats.models).length : 0

  // Cache and error stats
  const cache = stats.cache ?? { hit_rate: 0 }
  const errors = stats.errors ?? { rate: 0 }

  return (
    <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
      {/* Row 1 */}
      <StatCard
        icon={<IconHash size={18} />}
        label="Total Tokens"
        value={formatNumber(totalTokens)}
        sublabel={`In: ${formatNumber(tokens.input)} / Out: ${formatNumber(tokens.output)}`}
      />
      <StatCard
        icon={<IconCurrencyDollar size={18} />}
        label="Total Cost"
        value={formatCost(stats.overview.total_cost ?? 0, currency)}
        sublabel={formatDateRange(dateRange.start, dateRange.end)}
      />
      <StatCard
        icon={<IconTerminal2 size={18} />}
        label="Commands"
        value={formatNumber(commands)}
        sublabel={`Avg ${(interactions?.avg_tools_per_command ?? 0).toFixed(1)} tools/cmd`}
      />
      <StatCard
        icon={<IconMessageCircle size={18} />}
        label="Models Used"
        value={String(modelsCount)}
        sublabel={Object.keys(stats.models ?? {}).slice(0, 2).map(formatModelName).join(', ')}
      />

      {/* Row 2 */}
      <StatCard
        icon={<IconHandStop size={18} />}
        label="Interruption Rate"
        value={formatPercent(interactions?.interruption_rate)}
        sublabel={`${formatNumber(interactions?.commands_followed_by_interruption ?? 0)} of ${formatNumber(commands)} commands`}
      />
      <StatCard
        icon={<IconRoute size={18} />}
        label="Steps / Command"
        value={(commands > 0 ? steps / commands : 0).toFixed(1)}
        sublabel={`${formatNumber(steps)} total steps`}
      />
      <StatCard
        icon={<IconTool size={18} />}
        label="Tool Use Rate"
        value={toolUse ? formatPercent(toolUse.percentage_requiring_tools) : '–'}
        sublabel={
          toolUse
            ? `${formatNumber(toolUse.commands_requiring_tools)} cmds with tools`
            : toolUseMessage
        }
      />
      <StatCard
        icon={<IconDatabase size={18} />}
        label="Cache Hit Rate"
        value={formatPercent(cache.hit_rate ?? 0)}
        sublabel={`Error rate: ${formatPercent((errors.rate ?? 0) * 100)}`}
      />
    </div>
  )
}
