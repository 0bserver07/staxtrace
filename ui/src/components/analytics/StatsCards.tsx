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
import type { DashboardStats } from '../../types/api'
import { formatCost, formatNumber, formatModelName } from '../../services/format'
import { useCurrency } from '../../services/currency'

interface StatsCardsProps {
  stats: DashboardStats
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

export default function StatsCards({ stats }: StatsCardsProps) {
  const { currency } = useCurrency()
  if (!stats?.overview) return null

  const tokens = stats.overview.total_tokens ?? { input: 0, output: 0, cache_read: 0, cache_creation: 0 }
  const totalTokens = tokens.input + tokens.output + tokens.cache_read + tokens.cache_creation
  const interactions = stats.user_interactions ?? {
    user_commands_analyzed: 0,
    avg_tools_per_command: 0,
    total_assistant_steps: 0,
    percentage_requiring_tools: 0,
  }
  const dateRange = stats.overview.date_range ?? { start: '', end: '' }
  const modelsCount = stats.models ? Object.keys(stats.models).length : 0

  // Compute interruption rate from daily stats
  const dailyEntries = stats.daily_stats ? Object.values(stats.daily_stats) : []
  const totalCommands = dailyEntries.reduce((sum, d) => sum + (d.user_commands ?? 0), 0)
  const totalInterrupted = dailyEntries.reduce((sum, d) => sum + (d.interrupted_commands ?? 0), 0)
  const interruptionRate = totalCommands > 0 ? (totalInterrupted / totalCommands) * 100 : 0

  // Steps per command
  const stepsPerCommand = interactions.user_commands_analyzed > 0
    ? interactions.total_assistant_steps / interactions.user_commands_analyzed
    : 0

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
        sublabel={`${dateRange.start} - ${dateRange.end}`}
      />
      <StatCard
        icon={<IconTerminal2 size={18} />}
        label="Commands"
        value={formatNumber(interactions.user_commands_analyzed)}
        sublabel={`Avg ${(interactions.avg_tools_per_command ?? 0).toFixed(1)} tools/cmd`}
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
        value={formatPercent(interruptionRate)}
        sublabel={`${totalInterrupted} of ${totalCommands} commands`}
      />
      <StatCard
        icon={<IconRoute size={18} />}
        label="Steps / Command"
        value={stepsPerCommand.toFixed(1)}
        sublabel={`${formatNumber(interactions.total_assistant_steps)} total steps`}
      />
      <StatCard
        icon={<IconTool size={18} />}
        label="Tool Use Rate"
        value={formatPercent(interactions.percentage_requiring_tools ?? 0)}
        sublabel={`${formatNumber(interactions.commands_requiring_tools ?? 0)} cmds with tools`}
      />
      <StatCard
        icon={<IconDatabase size={18} />}
        label="Cache Hit Rate"
        value={formatPercent(cache.hit_rate ?? 0)}
        sublabel={
          errors.rate != null
            ? `Error rate: ${formatPercent(errors.rate)}`
            : undefined
        }
      />
    </div>
  )
}
