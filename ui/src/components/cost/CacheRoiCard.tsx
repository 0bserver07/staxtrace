import { useMemo, useState } from 'react'
import {
  IconDatabase,
  IconCircleCheck,
  IconCircleDashed,
  IconChevronRight,
} from '@tabler/icons-react'
import {
  Line,
  LineChart,
  ResponsiveContainer,
  Tooltip as RechartsTooltip,
} from 'recharts'
import type { CacheStats, DailyData, SessionCost } from '../../types/api'

interface CacheRoiCardProps {
  cache: CacheStats | null | undefined
  /**
   * Optional list of per-session cost + token breakdowns. When supplied, the
   * card exposes an expandable breakdown of the top 5 cache-saving sessions
   * ranked by `tokens.cache_read - tokens.cache_creation`.
   */
  sessionCosts?: SessionCost[]
  /**
   * Optional per-day aggregates keyed by ISO date. When each bucket contains
   * `tokens.cache_read` + `tokens.cache_creation`, the card renders a small
   * ROI trend sparkline (cache_read / cache_creation). Untyped at the prop
   * boundary so callers can pass either `Record<string, DailyData>` or a
   * looser shape.
   */
  dailyStats?: Record<string, DailyData | Record<string, unknown>>
}

interface SessionSaver {
  session_id: string
  tokens_saved: number
  cost_saved: number
}

interface RoiPoint {
  date: string
  ratio: number
}

import { formatCost, formatNumber } from '../../services/format'
import { useCurrency } from '../../services/currency'
import { useChartTheme } from '../charts/chartTheme'

/**
 * Backend's `cost_saved_base_units` is `tokens × $/M-token-rate` without the
 * /1M divisor (rates are stored as $/million in `infra/costs.py`). Convert to
 * actual dollars before formatting.
 */
const TOKEN_RATE_DIVISOR = 1_000_000

function tokensToDollars(value: number): number {
  return value / TOKEN_RATE_DIVISOR
}

function shortId(id: string): string {
  return id.length > 8 ? id.slice(0, 8) : id
}

/**
 * Compute top 5 cache-saving sessions, pro-rating overall `cost_saved` by each
 * session's share of total tokens saved. Pro-rating is a deliberate
 * approximation: per-session dollar savings isn't tracked directly and pricing
 * varies by model — the ratio gives a faithful ranking even when the absolute
 * number lags reality on mixed-model sessions.
 */
function computeTopSavers(
  sessionCosts: SessionCost[] | undefined,
  cache: CacheStats,
): SessionSaver[] {
  if (!sessionCosts || sessionCosts.length === 0) return []
  const totalTokensSaved = cache.tokens_saved ?? 0
  const totalCostSaved = tokensToDollars(cache.cost_saved_base_units ?? 0)
  const unitCost =
    totalTokensSaved > 0 ? totalCostSaved / totalTokensSaved : 0

  return sessionCosts
    .map((s) => {
      const read = s.tokens?.cache_read ?? 0
      const creation = s.tokens?.cache_creation ?? 0
      const tokens_saved = read - creation
      return {
        session_id: s.session_id,
        tokens_saved,
        cost_saved: Math.max(tokens_saved, 0) * unitCost,
      }
    })
    .filter((s) => s.tokens_saved > 0)
    .sort((a, b) => b.tokens_saved - a.tokens_saved)
    .slice(0, 5)
}

/** Extract ROI ratio points from `dailyStats`; returns `null` if insufficient. */
function computeRoiTrend(
  dailyStats: CacheRoiCardProps['dailyStats'],
): RoiPoint[] | null {
  if (!dailyStats) return null
  const points: RoiPoint[] = []

  for (const [date, bucket] of Object.entries(dailyStats)) {
    const tokens = (bucket as { tokens?: Record<string, unknown> })?.tokens
    if (!tokens || typeof tokens !== 'object') continue
    const read = Number((tokens as Record<string, unknown>).cache_read ?? 0)
    const creation = Number(
      (tokens as Record<string, unknown>).cache_creation ?? 0,
    )
    if (!Number.isFinite(read) || !Number.isFinite(creation)) continue
    if (creation <= 0) continue
    points.push({ date, ratio: read / creation })
  }

  if (points.length < 2) return null
  points.sort((a, b) => a.date.localeCompare(b.date))
  return points
}

/**
 * Hero card for cache ROI — the marquee metric for "am I getting my money's
 * worth?". ROI % is computed from tokens_saved vs tokens written into the
 * cache. When per-session + per-day data is available, the card also exposes
 * a top-5 session breakdown and a small ROI trend sparkline.
 */
export default function CacheRoiCard({
  cache,
  sessionCosts,
  dailyStats,
}: CacheRoiCardProps) {
  const { currency } = useCurrency()
  // #59: sparkline tooltip chrome follows the active theme.
  const palette = useChartTheme()
  // Session-saver disclosure is kept inline (not via `../common/ExpandableRow`)
  // because that primitive is `<tr>`-shaped and this card uses a flex/grid layout.
  const [expanded, setExpanded] = useState(false)

  const topSavers = useMemo(
    () => (cache ? computeTopSavers(sessionCosts, cache) : []),
    [sessionCosts, cache],
  )
  const trend = useMemo(() => computeRoiTrend(dailyStats), [dailyStats])

  if (!cache || (!cache.total_created && !cache.total_read)) {
    return (
      <div
        className="bg-gradient-to-br from-indigo-900/30 to-gray-50/50 dark:to-gray-900/30 rounded-lg p-6 border border-indigo-900/40"
        data-testid="cache-roi-card"
      >
        <div className="flex items-center gap-2 mb-3">
          <IconDatabase size={18} className="text-indigo-400" />
          <span className="text-xs text-gray-600 dark:text-gray-400 uppercase tracking-wider">Cache ROI</span>
        </div>
        <div className="text-gray-500 text-sm">No cache activity yet</div>
      </div>
    )
  }

  const tokensSaved = cache.tokens_saved ?? 0
  const tokensCreated = cache.total_created ?? 0
  const roiPct = tokensCreated > 0 ? (tokensSaved / tokensCreated) * 100 : 0
  // OpenAI, Google and others fill the cache for nothing and don't log it, so
  // there is no return to speak of: only what was read from it.
  const paidWrites = tokensCreated > 0
  const breakEven = cache.break_even_achieved === true
  // #40: below break-even (more tokens written to cache than read back) the
  // backend's modeled dollar figure can still come out positive while
  // `tokens_saved` is negative — painting a green "+$" beside a negative token
  // delta. Clamp so the two stats can never disagree in sign.
  const rawCostSaved = tokensToDollars(cache.cost_saved_base_units ?? 0)
  const costSaved = breakEven ? rawCostSaved : Math.min(rawCostSaved, 0)
  const hitRate = cache.hit_rate ?? 0

  const canToggle = topSavers.length > 0

  return (
    <div
      className="bg-gradient-to-br from-indigo-900/40 to-gray-50/60 dark:to-gray-900/40 rounded-lg p-6 border border-indigo-900/50"
      data-testid="cache-roi-card"
    >
      <div className="flex items-center gap-2 mb-3">
        <IconDatabase size={18} className="text-indigo-400" />
        <span className="text-xs text-gray-600 dark:text-gray-400 uppercase tracking-wider">Cache ROI</span>
        <div className="flex-1" />
        {!paidWrites ? null : breakEven ? (
          <span className="inline-flex items-center gap-1 text-[10px] text-green-800 dark:text-green-300 bg-green-100 dark:bg-green-900/40 border border-green-300 dark:border-green-800 rounded-full px-2 py-0.5">
            <IconCircleCheck size={10} /> break-even
          </span>
        ) : (
          <span className="inline-flex items-center gap-1 text-[10px] text-amber-800 dark:text-amber-300 bg-amber-100 dark:bg-amber-900/30 border border-amber-300 dark:border-amber-800 rounded-full px-2 py-0.5">
            <IconCircleDashed size={10} /> below break-even
          </span>
        )}
      </div>

      <div className="flex items-end gap-5">
        <div className="flex-1 min-w-0">
          <div className="text-5xl font-bold text-indigo-700 dark:text-indigo-300 leading-none">
            {(paidWrites ? roiPct : hitRate).toFixed(0)}
            <span className="text-2xl text-indigo-600/80 dark:text-indigo-400/80 align-top ml-1">%</span>
          </div>
          <div className="text-xs text-gray-500 mt-1">
            {paidWrites ? 'return on cache writes' : 'of the tokens sent came from the cache'}
          </div>
        </div>
        {trend ? (
          <div
            className="w-28 h-12 shrink-0"
            aria-label="Cache ROI trend sparkline"
            data-testid="cache-roi-sparkline"
          >
            <ResponsiveContainer width="100%" height="100%">
              <LineChart data={trend} margin={{ top: 2, right: 2, bottom: 2, left: 2 }}>
                <RechartsTooltip
                  contentStyle={{
                    ...palette.tooltipContent,
                    borderRadius: '4px',
                    fontSize: '10px',
                    padding: '4px 6px',
                  }}
                  labelStyle={palette.tooltipLabel}
                  formatter={(value: number) => [`${value.toFixed(2)}×`, 'read / created']}
                />
                <Line
                  type="monotone"
                  dataKey="ratio"
                  stroke="#A5B4FC"
                  strokeWidth={1.5}
                  dot={false}
                  isAnimationActive={false}
                />
              </LineChart>
            </ResponsiveContainer>
          </div>
        ) : null}
      </div>

      <div className="grid grid-cols-3 gap-4 mt-5 pt-4 border-t border-indigo-900/30">
        <div>
          <div className="text-[10px] text-gray-500 uppercase tracking-wider">Tokens Saved</div>
          <div className="text-lg font-semibold text-gray-900 dark:text-gray-100 mt-0.5">{formatNumber(tokensSaved)}</div>
        </div>
        <div>
          <div className="text-[10px] text-gray-500 uppercase tracking-wider">Cost Saved</div>
          <div
            className={`text-lg font-semibold mt-0.5 ${
              costSaved > 0
                ? 'text-green-700 dark:text-green-300'
                : costSaved < 0
                  ? 'text-red-700 dark:text-red-300'
                  : 'text-gray-900 dark:text-gray-100'
            }`}
          >
            {formatCost(costSaved, currency)}
          </div>
        </div>
        <div>
          <div className="text-[10px] text-gray-500 uppercase tracking-wider">Hit Rate</div>
          <div className="text-lg font-semibold text-gray-900 dark:text-gray-100 mt-0.5">{hitRate.toFixed(1)}%</div>
        </div>
      </div>

      {canToggle ? (
        <div className="mt-4 pt-3 border-t border-indigo-900/30">
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            aria-expanded={expanded}
            className="w-full flex items-center gap-1.5 text-[11px] text-indigo-700 dark:text-indigo-300 hover:text-indigo-800 dark:hover:text-indigo-200 uppercase tracking-wider focus:outline-none focus:text-indigo-800 dark:focus:text-indigo-200"
            data-testid="cache-roi-toggle"
          >
            <IconChevronRight
              size={12}
              className={`transition-transform ${expanded ? 'rotate-90' : ''}`}
            />
            <span>Top cache savers</span>
            <span className="text-gray-500 normal-case tracking-normal">
              · top {topSavers.length} of {sessionCosts?.length ?? 0}
            </span>
          </button>
          {expanded ? (
            <ul
              className="mt-3 divide-y divide-indigo-900/20 rounded border border-indigo-900/30 bg-gray-50/60 dark:bg-gray-900/40"
              data-testid="cache-roi-savers"
            >
              {topSavers.map((s) => (
                <li
                  key={s.session_id}
                  className="flex items-center justify-between px-3 py-2 text-xs"
                >
                  <code className="text-indigo-700 dark:text-indigo-300 font-mono">{shortId(s.session_id)}</code>
                  <div className="flex items-center gap-4 text-right">
                    <div>
                      <div className="text-gray-900 dark:text-gray-100 font-semibold">
                        {formatNumber(s.tokens_saved)}
                      </div>
                      <div className="text-[10px] text-gray-500 uppercase tracking-wider">
                        tokens
                      </div>
                    </div>
                    <div>
                      <div className="text-green-700 dark:text-green-300 font-semibold">
                        {formatCost(s.cost_saved, currency)}
                      </div>
                      <div className="text-[10px] text-gray-500 uppercase tracking-wider">
                        saved
                      </div>
                    </div>
                  </div>
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}
