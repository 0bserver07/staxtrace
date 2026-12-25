// ---------------------------------------------------------------------------
// Analytics expansion re-exports (see ./analytics.ts)
// ---------------------------------------------------------------------------

export type {
  SessionCost,
  CommandCost,
  ToolCost,
  TokenComposition,
  OutlierCommand,
  Outliers,
  RetrySignal,
  SessionEfficiency,
  ErrorCost,
  TrendMetrics,
  Trends,
} from './analytics'

import type {
  SessionCost,
  CommandCost,
  ToolCost,
  TokenComposition,
  Outliers,
  RetrySignal,
  SessionEfficiency,
  ErrorCost,
  Trends,
} from './analytics'

export interface Project {
  dir_name: string
  display_name: string
  log_path: string
  last_modified: number
  first_seen: number
  total_size_mb: number
  file_count: number
  url_slug: string
  stats?: ProjectStats | null
  // Multi-provider polish (spec.md §6 Step 5). The backend currently merges
  // provider-duplicates of one slug at the API layer, so this is optional —
  // a single string when one provider, or a comma-joined list (e.g.
  // `"claude,codex"`) when a slug appears under multiple providers. Renders
  // as the "unknown" chip when missing.
  provider?: string
  // Git worktrees of this project have no row of their own. What was spent in
  // them is not part of `stats`.
  worktree_count?: number
  worktree_sessions?: number
  worktree_cost?: number
}

export interface ProjectStats {
  total_input_tokens: number
  total_output_tokens: number
  total_cache_read: number
  total_cache_write: number
  total_commands: number
  avg_steps_per_command: number
  first_message_date: string | null
  last_message_date: string | null
  total_cost: number
}

export interface ProjectsResponse {
  projects: Project[]
  total_count: number
  // Resolved (clamped) page bounds echoed by the server so a paging client can
  // compute the next offset. Optional: older server builds may omit them.
  limit?: number
  offset?: number
  has_more: boolean
}

export interface SetProjectResponse {
  status: string
  project_path: string
  log_path: string
  log_dir_name: string
  message: string
}

export interface JsonlFile {
  name: string
  created: number
  modified: number
  size: number
  messages?: number
  /** What the user typed. */
  prompts?: number
  /** Replies of the model, those of sub-agents too. */
  replies?: number
  input_tokens?: number
  output_tokens?: number
  model?: string | null
  title?: string | null
  tool_calls?: number
  estimated_cost?: number
  /** The overall mark of a local model, 1 to 10. */
  grade?: number | null
  // Multi-provider polish (spec.md §6 Step 5). Source provider — `claude`,
  // `codex`, `cursor`, `cline`, etc. Optional during rollout: when missing,
  // ProviderChip renders as gray "unknown".
  provider?: string
  // Multi-provider polish (spec.md §3.1). Cursor's vscdb does not surface
  // per-message tokens, so its cost is derived from estimated token counts.
  // Future Cline / opencode adapters may set this too. Optional until the
  // backend (sessions route + aggregator) propagates the flag.
  cost_source?: 'estimated' | 'actual'
}

/**
 * The currency block of every response that carries a cost. Costs are in US
 * dollars, so `rate_from_usd` is 1.
 *
 * `warning` is set when the settings still name another currency. The dashboard
 * shows it as a banner.
 */
export interface CurrencyInfo {
  code: string
  symbol: string
  rate_from_usd: number
  warning?: string | null
}

/**
 * `/api/jsonl-files` response shape since v0.6.0. The bare list of files
 * was wrapped to also expose the active currency for the dashboard's
 * cost-per-session column.
 */
export interface JsonlFilesResponse {
  files: JsonlFile[]
  currency: CurrencyInfo
}

export interface JsonlContentResponse {
  lines: Record<string, unknown>[]
  total_lines: number
  metadata: {
    session_id: string
    file_size: number
    created: number
    modified: number
    first_timestamp: string | null
    last_timestamp: string | null
    duration_minutes: number | null
    cwd: string
  }
}

// ---------------------------------------------------------------------------
// Message (from /api/messages)
// ---------------------------------------------------------------------------

export interface MessageTokens {
  input: number
  output: number
  cache_creation: number
  cache_read: number
}

export interface MessageTool {
  name: string
  input: unknown
  id: string
}

export interface Message {
  session_id: string
  type: string // "user", "assistant", "tool_use", "tool_result", etc.
  timestamp: string
  model: string | null
  content: string
  tools: MessageTool[]
  tokens: MessageTokens | null
  cwd: string | null
  uuid: string
  parent_uuid: string | null
  is_sidechain: boolean
  has_tool_result: boolean
  error: boolean
  message_id: string
  _raw_data: unknown
}

// ---------------------------------------------------------------------------
// Paginated messages (GET /api/messages)
// ---------------------------------------------------------------------------

export interface MessagesPage {
  messages: Message[]
  total: number
  page: number
  per_page: number
  total_pages: number
  start_index: number
  end_index: number
}

// ---------------------------------------------------------------------------
// Dashboard top-level shape (GET /api/dashboard-data)
// ---------------------------------------------------------------------------

export interface DashboardData {
  statistics: DashboardStats
  /** None of the project's agents is among the chosen ones; no statistics then. */
  filtered?: boolean
  /** The agents that worked in the project, whatever the filter. */
  providers: string[]
  is_reindexing: boolean
  config: {
    messages_initial_load: number
    max_date_range_days: number
  }
  // Stamped at the top level of /api/dashboard-data since v0.6.0. The UI
  // reads this to render cost figures in the active currency without
  // re-fetching settings on every component.
  currency?: CurrencyInfo
}

// ---------------------------------------------------------------------------
// statistics sub-objects
// ---------------------------------------------------------------------------

/** What the stored summaries know of a project, so it comes at once. */
export interface DashboardStats {
  overview: OverviewStats
  tools: ToolStats
  sessions: SessionStats
  daily_stats: Record<string, DailyData>
  errors: ErrorStats
  models: Record<string, ModelData>
  user_interactions: UserInteractionStats
  cache: CacheStats
}

/**
 * What only a reading of the project's messages tells (GET /api/stats). On a
 * large project it takes seconds the first time.
 */
export interface ProjectStats {
  daily_stats: Record<string, FullDailyData>
  hourly_pattern: HourlyPattern
  user_interactions: UserInteractionStats & ToolUseStats
  trends: Trends
}

export interface OverviewStats {
  project_name: string
  log_dir_name: string
  project_path: string
  total_messages: number
  date_range: {
    start: string
    end: string
  }
  total_sessions: number
  message_types: Record<string, number>
  total_tokens: {
    input: number
    output: number
    cache_creation: number
    cache_read: number
  }
  total_cost: number
}

export interface ToolStats {
  usage_counts: Record<string, number>
}

export interface SessionStats {
  count: number
}

export interface DailyModelCost {
  input_cost: number
  output_cost: number
  cache_creation_cost: number
  cache_read_cost: number
  total_cost: number
}

export interface DailyData {
  messages: number
  sessions: number
  tokens: {
    input: number
    output: number
    cache_creation: number
    cache_read: number
  }
  cost: {
    total: number
    by_model: Record<string, DailyModelCost>
  }
}

export interface FullDailyData extends DailyData {
  user_commands: number
  interrupted_commands: number
  interruption_rate: number
  errors: number
  assistant_messages: number
  error_rate: number
}

export interface HourlyPattern {
  messages: Record<string, number>
  tokens: Record<string, {
    input: number
    output: number
    cache_creation: number
    cache_read: number
  }>
}

export interface ErrorStats {
  total: number
  /** Share of all messages, 0..1. */
  rate: number
  by_category: Record<string, number>
}

export interface ModelData {
  count: number
  input_tokens: number
  output_tokens: number
  cache_creation_tokens: number
  cache_read_tokens: number
}

export interface UserInteractionStats {
  user_commands_analyzed: number
  commands_followed_by_interruption: number
  /** 0..100 */
  interruption_rate: number
  total_tools_used: number
  total_assistant_steps: number
  avg_tools_per_command: number
  avg_steps_per_command: number
}

export interface ToolUseStats {
  commands_requiring_tools: number
  /** 0..100 */
  percentage_requiring_tools: number
}

/** One prompt and what was done for it (GET /api/commands). */
export interface CommandRow {
  interaction_id: string
  session_id: string
  timestamp: string
  /** The first 200 characters. */
  prompt_preview: string
  cost: number
  tokens: Partial<MessageTokens>
  tools_used: number
  steps: number
  models_used: string[]
  had_error: boolean
}

export interface CommandsPage {
  commands: CommandRow[]
  total: number
  offset: number
  limit: number
}

// §D2: shape of /api/tool-distribution — split off /api/dashboard-data so the
// Overview chart can lazy-fetch the bucket map post-mount.
export interface ToolDistributionResponse {
  tool_count_distribution: Record<string, number>
}

export interface CacheStats {
  total_created: number
  total_read: number
  /** Share of the tokens sent that came from the cache, 0..100. */
  hit_rate: number
  efficiency: number
  tokens_saved: number
  cost_saved_base_units: number
  break_even_achieved: boolean
}

// ---------------------------------------------------------------------------
// Q&A types
// ---------------------------------------------------------------------------

export type ResolutionStatus = 'resolved' | 'looped' | 'abandoned' | 'open'

export interface QAPair {
  id: string
  session_id: string
  project: string
  question_text: string
  answer_text: string
  question_snippet: string | null
  answer_snippet: string | null
  code_snippets: string[]
  tools_used: string[]
  timestamp: string
  model?: string
  num_attempts: number
  resolution_status: ResolutionStatus
  loop_count: number
  // These may appear on detail responses
  tags?: string[]
  has_code?: boolean
  code_languages?: string[]
  complexity_score?: number
}

export interface QAListResponse {
  results: QAPair[]
  total: number
  page: number
  per_page: number
  total_pages: number
}

export interface QADetailResponse {
  id: string
  session_id: string
  project: string
  question_text: string
  answer_text: string
  code_snippets: string[]
  tools_used: string[]
  timestamp: string
  model?: string
  num_attempts: number
  created_at?: string
}

// ---------------------------------------------------------------------------
// Search types
// ---------------------------------------------------------------------------

export interface SearchResult {
  id: number
  session_id: string
  project: string
  role: string
  content: string
  snippet: string
  timestamp: string
  model?: string
  tokens_input: number
  tokens_output: number
  relevance: number
}

export interface SearchResponse {
  results: SearchResult[]
  total: number
  page: number
  per_page: number
  total_pages: number
  query: string
}

// ---------------------------------------------------------------------------
// Tag types
// ---------------------------------------------------------------------------

export interface Tag {
  name: string
  count: number
  category: string
  color: string
}

export interface TagCloudResponse {
  tags: Tag[]
  total_sessions: number
}

export interface TagBrowseResponse {
  tag: string
  sessions: TagBrowseSession[]
  count: number
}

export interface TagBrowseSession {
  session_id: string
  source: string[]
}

export interface SessionTags {
  session_id: string
  auto_tags: string[]
  manual_tags: string[]
  all_tags: string[]
}

// ---------------------------------------------------------------------------
// Bookmark types
// ---------------------------------------------------------------------------

export interface Bookmark {
  id: string
  session_id: string
  title: string
  message_index?: number
  notes: string
  tags: string[]
  created_at: string
}

export interface BookmarkListResponse {
  bookmarks: Bookmark[]
}

// ---------------------------------------------------------------------------
// v0.6.0 follow-up surfaces — Compare, Yield, Plan, Optimize, Context-budget.
// Keep them in lockstep with the route response bodies; missing/optional
// fields are noted inline.
// ---------------------------------------------------------------------------

/**
 * Per-model row from `GET /api/compare`, sorted by `total_cost` descending.
 * `one_shot_pct` and `cache_hit_rate` are fractions, 0..1.
 */
export interface ModelStats {
  model: string
  provider: string
  sessions: number
  calls: number
  one_shot_pct: number
  /** Replies in the sessions this was the main model of, per session. */
  calls_per_session: number
  /** Share of the tokens sent that came from the cache. */
  cache_hit_rate: number
  cost_per_call: number
  cost_per_session: number
  total_cost: number
  total_tokens: number
}

export interface CompareResponse {
  period: string
  models: ModelStats[]
  generated: number
}

/**
 * One row of the per-provider cost rollup served by
 * `/api/cost-data/by-provider`. Powers the Cost tab's
 * `CostByProviderCard`.
 *
 * `cost_usd` is already converted into the active currency by the route
 * (despite the name — kept for parity with the rest of the codebase). The
 * `currency` block on the parent response carries the symbol/code.
 */
export interface CostByProviderRow {
  provider: string
  cost_usd: number
  message_count: number
  session_count: number
}

export interface CostByProviderResponse {
  period: string
  rows: CostByProviderRow[]
  currency: CurrencyInfo
}

/**
 * One session's yield classification — `services/yield_tracker.py::YieldEntry`
 * with `cost_usd` already converted to the active currency by the route.
 */
export type YieldClassification = 'productive' | 'reverted' | 'abandoned' | 'no_repo'

export interface YieldEntry {
  session_id: string
  project_slug: string
  cwd: string
  started_at: string
  cost_usd: number
  classification: YieldClassification
  follow_commit_sha: string | null
  follow_commit_msg: string | null
  follow_commit_age_hours: number | null
  /** The pull requests its commits came in with. */
  pr: PullRequestOutcome[]
  /** The checks that ran on its commits. */
  ci_runs: CiRunOutcome[]
  /** The commits it made or had a part in, oldest first. */
  commits: LinkedCommit[]
}

/** A commit that is linked to a session, and what became of it. */
export interface LinkedCommit {
  commit_sha: string
  repo_slug: string
  committed_at: string
  subject: string | null
  files: number | null
  link_type: 'authored' | 'co-authored' | 'inferred-by-touch'
  /** From 0.5 to 1; less likely links are left out. */
  confidence: number
  pr_number: number | null
  /** How many commits changed the same files in the 30 days after. */
  later_commits: number
  last_later_at: string | null
  reverted_by: string | null
  reverted_at: string | null
}

export interface PullRequestOutcome {
  provider: string
  repo_slug: string
  pr_number: number
  title: string | null
  state: string
  merged_at: string | null
  reverted_at: string | null
  author: string | null
}

export interface CiRunOutcome {
  provider: string
  repo_slug: string
  run_id: string
  commit_sha: string
  status: string
  workflow_name: string | null
  started_ts: string | null
  completed_ts: string | null
}

export interface YieldSummary {
  productive: number
  reverted: number
  abandoned: number
  no_repo: number
  total: number
  productive_cost: number
  reverted_cost: number
  abandoned_cost: number
  no_repo_cost: number
  total_cost: number
}

export interface YieldResponse {
  period: string
  summary: YieldSummary
  entries: YieldEntry[]
  currency: CurrencyInfo
  warning: string
}

/**
 * One abandoned fork branch — `reports/forks.py::AbandonedBranch`, with
 * `cost_usd` already converted to the active currency by the route.
 */
export interface AbandonedBranch {
  session_id: string
  fork_uuid: string
  branch_head_uuid: string
  message_count: number
  cost_usd: number
  token_total: number
  sidechain: boolean
  last_ts: string | null
  session_last_ts: string | null
  gap_seconds: number | null
  reason: string
}

/**
 * Fork / sidechain economics — `reports/forks.py::ForkReport`. Dollar figures
 * are pre-converted to the active currency by `GET /api/forks`.
 */
export interface ForkReportData {
  sidechain_message_count: number
  sidechain_cost_usd: number
  sidechain_token_total: number
  total_cost_usd: number
  total_token_total: number
  total_message_count: number
  sidechain_cost_share: number
  sidechain_token_share: number
  fork_point_count: number
  abandoned_branch_count: number
  abandoned_cost_usd: number
  abandoned_branches: AbandonedBranch[]
}

export interface ForksResponse {
  period: string
  scope: string
  report: ForkReportData
  currency: CurrencyInfo
  warning: string
}

// ---------------------------------------------------------------------------
// Comparative benchmark engine (`GET /api/benchmark`, spec 26 / issue #99).
// An observational "which model wins for your work" verdict over the user's own
// history, with the full statistical-honesty machinery. All cost fields are
// pre-converted to the active currency by the route.
// ---------------------------------------------------------------------------

/** A cost point estimate with its confidence interval (currency-converted). */
export interface BenchmarkCostBlock {
  point: number | null
  ci: [number, number] | null
}

/** One model's row within a stratum. */
export interface BenchmarkModelRow {
  model: string
  n: number
  qualified: boolean
  coverage: number
  success_measured_n: number
  success_rate: { point: number | null; ci_wilson: [number, number] | null }
  cost_per_outcome: BenchmarkCostBlock
  median_cost: BenchmarkCostBlock
  median_turns: number
  reasoning_share: number
  composite: number
}

export type BenchmarkCellVerdict = 'clear' | 'weak' | 'insufficient evidence'

/** One (intent × size) stratum: like-for-like tasks. */
export interface BenchmarkStratum {
  intent: string
  size_band: string
  models: BenchmarkModelRow[]
  assignment_balance: Record<string, number>
  cell_verdict: BenchmarkCellVerdict
  winner: string | null
  effect: {
    success_risk_difference?: number
    cost_relative_delta?: number
    statistically_separated?: boolean
    practically_separated?: boolean
  }
}

export type BenchmarkConfidence = 'none' | 'low' | 'medium' | 'high'

export interface BenchmarkVerdict {
  headline: string
  winning_model: string | null
  confidence: BenchmarkConfidence
  cost_per_outcome_usd: number | null
  runner_up: string | null
  caveats: string[]
}

export interface BenchmarkReportData {
  verdict: BenchmarkVerdict
  strata: BenchmarkStratum[]
  coverage: {
    sessions_total: number
    sessions_scored: number
    grade_coverage: number
  }
  rubric_version: number
  weights: Record<string, number>
  ci_level: number
  success_threshold: number
  warning: string
  method_notes: string[]
}

export interface BenchmarkResponse {
  period: string
  scope: string
  report: BenchmarkReportData
  currency: CurrencyInfo
  warning: string | null
}

/**
 * Plan + usage payload from `GET /api/plan`. Both fields are nullable —
 * when no plan is configured, the route returns `{plan: null, usage: null}`
 * and the UI should hide the widget rather than render an empty card.
 */
export interface Plan {
  name: string
  monthly_usd: number
  reset_day: number
}

export interface PlanUsage {
  used: number
  budget: number
  remaining: number
  pct: number
  projected: number
  status: 'ok' | 'warn' | 'over'
  period_start: string
  period_end: string
  days_so_far: number
  days_in_period: number
}

/**
 * Burn-projector v2 forecast block. Always present in the v0.8.x+
 * `/api/plan` response when a plan is configured; null otherwise.
 *
 * `projection_method` is `"weighted-7d"` once the active period has
 * accumulated at least 3 daily samples, else `"linear"`. Dollar fields
 * are pre-converted to the active currency by the route, same as
 * `usage.used` / `usage.budget` etc., so the UI uses `formatCost(...)`
 * uniformly.
 */
export interface PlanProjection {
  projected_month_end_usd: number
  projection_method: 'linear' | 'weighted-7d'
  daily_burn_usd: number
  /** Calendar-days until cumulative spend hits the budget at current burn. */
  days_to_limit: number | null
  /** Sorted, deduped percentage thresholds (default [50, 75, 90]). */
  thresholds: number[]
  /** Highest configured threshold the user has met or exceeded; null if none. */
  crossed_threshold: number | null
  /** Human-readable banner string; null when no alert applies. */
  alert: string | null
}

export interface PlanResponse {
  plan: Plan | null
  usage: PlanUsage | null
  projection?: PlanProjection | null
}

// ---------------------------------------------------------------------------
// Spend budgets (`GET/PUT/DELETE /api/budgets`) — cost-intelligence audit #7p2.
// A user-set monthly and/or daily spend ceiling, distinct from the
// subscription-modelling `Plan` above. Either leg may be null (unset).
// Dollar fields inside `status` are pre-converted to the active currency.
// ---------------------------------------------------------------------------

/** One band of the budget traffic-light: below 80%, ≥80%, or over 100%. */
export type BudgetBand = 'under' | 'approaching' | 'over'

/** One budget leg's current status (monthly or daily). All dollars in display currency. */
export interface BudgetLegStatus {
  budget: number
  used: number
  remaining: number
  /** Dimensionless % of the ceiling used (computed pre-conversion). */
  pct: number
  status: BudgetBand
}

export interface BudgetStatus {
  monthly: BudgetLegStatus | null
  daily: BudgetLegStatus | null
  /** Linear month-end projection (display currency); null when no monthly budget. */
  projected_month_end: number | null
  /** True when the projection exceeds the monthly ceiling; null when unset. */
  projection_overruns: boolean | null
  /** Models that drove the in-window spend (for captioning). */
  models: string[]
}

export interface BudgetConfig {
  monthly_usd: number | null
  daily_usd: number | null
}

export interface BudgetResponse {
  budget: BudgetConfig
  /** Null when no budget is set — render an "add a budget" CTA. */
  status: BudgetStatus | null
  currency: CurrencyInfo
}

/** Request body for `PUT /api/budgets`. Omit a field to leave it; null to clear it. */
export interface BudgetUpdate {
  monthly_usd?: number | null
  daily_usd?: number | null
}

// ---------------------------------------------------------------------------
// Cross-provider what-if (`GET /api/whatif`) — reprice the project's actual
// token workload against a curated candidate set. Dollar fields are
// pre-converted to the active currency; `delta_pct` is dimensionless.
// ---------------------------------------------------------------------------

export interface WhatIfTokens {
  input: number
  output: number
  cache_read: number
  cache_create: number
  total: number
}

export interface WhatIfCandidate {
  provider: string
  model: string
  label: string
  cost_usd: number
  /** cost_usd − actual (negative = cheaper than what was spent). */
  delta_usd: number
  /** delta vs actual as a %, or null when there is no actual spend. */
  delta_pct: number | null
}

export interface WhatIfResponse {
  scope: 'project' | 'all'
  project_slug: string | null
  tokens: WhatIfTokens
  actual: { cost_usd: number; models: string[] }
  /** Sorted cheapest-first. */
  candidates: WhatIfCandidate[]
  cheapest: WhatIfCandidate | null
  currency: CurrencyInfo
}

/**
 * One structural finding from `GET /api/optimize`. Mirrors
 * `reports/optimize.py::Finding`. The route also returns a legacy `waste`
 * list (looped Q&A); the new dashboard panel only uses `patterns`.
 */
export type FindingSeverity = 'high' | 'medium' | 'low'

export interface Finding {
  pattern_id: string
  severity: FindingSeverity
  title: string
  description: string
  affected_count: number
  suggested_fix: string
  estimated_waste_tokens: number | null
  /** Dollar value of `estimated_waste_tokens`, priced via `compute_cost`.
   *  Null when the detector has no token estimate to price. */
  estimated_waste_usd: number | null
  details: Record<string, unknown>
}

/**
 * One flagged cost outlier from `GET /api/optimize` (`anomalies.anomalies[]`).
 * Mirrors `reports/anomaly.py::CostAnomaly`.
 */
export interface CostAnomaly {
  kind: 'day' | 'session'
  key: string
  cost_usd: number
  baseline_usd: number
  deviation_usd: number
  ratio: number | null
  score: number
  method: 'mad' | 'stddev'
  reason: string
  details: Record<string, unknown>
}

/** The `anomalies` block of `OptimizeResponse`. */
export interface CostAnomalyResult {
  method: 'mad' | 'stddev' | 'none'
  k: number
  anomalies: CostAnomaly[]
  day_count: number
  session_count: number
}

export interface OptimizeResponse {
  scope: string
  waste: unknown[]
  patterns: Finding[]
  /** Σ of every pattern's `estimated_waste_usd` (priced waste headline). */
  total_waste_usd?: number
  anomalies?: CostAnomalyResult
}

/**
 * Per-session context-budget payload from `GET /api/context-budget`. Source:
 * `services/context_budget.py::ContextBudget`. `slices` is the per-source
 * breakdown the panel renders.
 */
export interface ContextSlice {
  name: string
  tokens: number
  source_path: string | null
}

export interface ContextBudget {
  total_tokens: number
  slices: ContextSlice[]
  cost_per_session_usd: number
  estimated_monthly_cost_usd: number
  heuristic: string
}

// ---------------------------------------------------------------------------
// GET /api/etl/status: is everything read, and is somebody reading?
//
//   - live    → every session is in, and new ones are read as they are written
//   - syncing → sessions are being read, or totals corrected
//   - stale   → nobody reads new sessions
//   - error   → the last backfill failed
// ---------------------------------------------------------------------------

export type EtlHealth = 'live' | 'syncing' | 'stale' | 'error'

export interface EtlWatcherStatus {
  running: boolean
  doing: 'reading' | 'correcting' | 'watching' | null
  // How many of the logs have been looked at, while `doing` is 'reading'.
  files_read: number | null
  files: number | null
  // When the summaries last gained something.
  last_refresh_ts: string | null
  seconds_since_refresh: number | null
  // The process that reads.
  lock_held_by: number | null
}

export interface EtlMartStatus {
  watermark: number
  row_count: number
  last_refresh_ts: string | null
}

export interface EtlEventsStatus {
  total: number
  max_id: number
  by_provider: Record<string, number>
  by_cost_source: Record<string, number>
}

// The run that a POST /api/etl/backfill started, while it is under way.
export interface EtlBackfillJob {
  job_id: string
  started_at: string
  force: boolean
  status: string
}

// Most-recently completed backfill — populated by the same module's
// last-job slot. Retained for `LAST_JOB_TTL_SECONDS` (30s) so the
// dashboard has a chance to render the outcome before the slot
// garbage-collects on read. ``error`` is populated only when
// ``status === "failed"``; success completions omit it.
export type EtlBackfillFinalStatus = 'complete' | 'failed'

export interface EtlCompletedJob {
  job_id: string
  started_at: string
  completed_at: string
  force: boolean
  status: EtlBackfillFinalStatus
  error?: string | null
}

// Mart coverage — how many store projects have a `project_mart` row at all.
// `projects_without_mart` > 0 means the dashboard is serving some projects
// from the slower bulk-SQL fallback (or, for seeded-but-empty rows, from
// nothing), so it's the number that says whether a backfill is still owed.
// `projects_without_mart_sample` carries a handful of project ids for
// diagnostics. Optional: emitted by /api/etl/status since the coverage block
// landed, absent on older server builds.
export interface EtlCoverageStatus {
  projects: number
  projects_with_mart: number
  projects_without_mart: number
  projects_without_mart_sample: number[]
}

export interface EtlStatusResponse {
  watcher: EtlWatcherStatus
  marts: Record<string, EtlMartStatus>
  events: EtlEventsStatus
  coverage?: EtlCoverageStatus
  // Events some summary doesn't have yet.
  events_behind: number
  health: EtlHealth
  current_job: EtlBackfillJob | null
  last_job: EtlCompletedJob | null
}

// 202 Accepted body returned by POST /api/etl/backfill once the
// background task has been queued. Poll /api/etl/status to track
// progress via `current_job`.
export interface EtlBackfillResponse {
  job_id: string
  started_at: string
}

// ---------------------------------------------------------------------------
// The agents a session worked with: /api/agent-teams/*.
// ---------------------------------------------------------------------------

export interface AgentTeamSummary {
  session_id: string
  project_slug: string
  project_display_name: string
  /** The team the session led; null when it only started sub-agents. */
  team_name: string | null
  /** How the session began. */
  title: string | null
  first_ts: string | null
  last_ts: string | null
  agent_count: number
  sub_agent_message_count: number
  lead_message_count: number
  description?: string | null
}

export interface AgentTeamMember {
  /** The id of the call that started it when no log of it is stored. */
  session_id: string
  agent_id: string | null
  agent_name: string
  /** The kind of sub-agent that was asked for, such as `Explore`. */
  agent_type: string | null
  is_lead: boolean
  parent_session_id: string | null
  message_count: number
  first_ts: string | null
  last_ts: string | null
  first_user_prompt: string | null
  model: string | null
  /** What its own replies cost, without those of the agents it started. */
  cost_usd: number
  /** What it was told to do. */
  spawn_prompt: string | null
  agent_role: 'lead' | 'teammate' | 'subagent'
}

export interface AgentTeamGraph {
  session_id: string
  team_name: string | null
  description?: string | null
  project_slug: string
  project_display_name: string
  lead: AgentTeamMember
  agents: AgentTeamMember[]
}

export interface AgentTeamListResponse {
  teams: AgentTeamSummary[]
}

export interface AgentTeamTranscriptResponse {
  session_id: string
  agent_session_id: string
  message_count: number
  messages: Array<{
    id: number
    seq: number
    timestamp: string
    role: string
    model: string | null
    content_text: string
    is_sidechain: boolean
    uuid: string | null
    parent_uuid: string | null
    [k: string]: unknown
  }>
}

// ---------------------------------------------------------------------------
// Playback — per-session (and per-project) tool-call timeline. One row per
// tool call; the dashboard "Playback" tab steps through them with a scrubber.
// See .notes/specs/10-playback-timeline.md (v1: event stream only).
// ---------------------------------------------------------------------------

export interface PlaybackEvent {
  /** 0-based index of this tool call in the full (unfiltered) stream. */
  seq: number
  /** ISO-8601 UTC timestamp of the message that issued the call. */
  ts: string
  /** `messages.id` of the issuing assistant message. */
  message_id: number
  /** Its number in the session, as `stax replay` shows it. */
  message_seq: number
  tool_name: string
  /** One-line label, e.g. "Edit routes/cost.py", "Bash: pytest". */
  summary: string
  /** File path the tool operated on, when applicable. */
  target_path: string | null
  /** Payload size in bytes (result text, or written content for writes). */
  byte_count: number | null
  /** Outcome — `false` on a recorded failure, `true` on success, `null` unknown. */
  success: boolean | null
  /** Wall-clock from call to result, in ms, when both timestamps are present. */
  duration_ms: number | null
  /** Up-to-200-char excerpt of the input/output (empty when not requested). */
  payload_excerpt: string
  /** Owning session id (redundant per-session; meaningful for project timelines). */
  session_id: string
}

export interface PlaybackResponse {
  session_id: string
  events: PlaybackEvent[]
  total: number
  /** `true` when `limit` capped the stream — more events exist. */
  truncated: boolean
}

export interface ProjectTimelineResponse {
  project_slug: string
  events: PlaybackEvent[]
  total: number
  truncated: boolean
}

// ---------------------------------------------------------------------------
// Context replay (issue #96) — the context-window analog of Playback. For a
// `seq` cutoff, the ordered message sequence that had accumulated as the
// model's context, each turn with a content preview, an estimated token
// footprint, its tool calls, and a running token total. Read-only + advisory:
// an unknown session yields an empty-but-valid body. MVP semantics = "the
// session's message sequence up to `at_seq`" (see services/context_replay.py).
// ---------------------------------------------------------------------------

export interface ContextReplayEvent {
  /** Message `seq` — file/wire order, i.e. chronological within the session. */
  seq: number
  role: string
  /** Capped preview of the turn's text (or a bracketed tool-activity stand-in). */
  content_preview: string
  /** Estimated token footprint of THIS message (chars/4 of text + tool payload). */
  tokens: number
  /** Running total through this message — monotonic non-decreasing over `seq`. */
  cumulative_tokens: number
  /** One-line labels for the tool calls this turn issued, e.g. "Edit a.py". */
  tool_calls: string[]
}

export interface ContextReplayResponse {
  session_id: string
  /** The `seq` cutoff echoed back; `null` when the whole session was returned. */
  at_seq: number | null
  message_count: number
  total_tokens: number
  events: ContextReplayEvent[]
  warnings: string[]
}

// ---------------------------------------------------------------------------
// Playback v2 — virtual-filesystem reconstruction at a point in time.
// ``GET /api/playback/{session_id}/fs?at=<iso>&paths=<csv>&include_content=…``
// replays Read/Write/Edit/MultiEdit/NotebookEdit calls up to ``at`` and
// returns the per-file state. See python-legacy: services/playback_fs.py.
// ---------------------------------------------------------------------------

/**
 * File-risk overlay (Spec 16). Only present when the file has at least one
 * past failure-mode session (reverted or failed) — the route omits the
 * `risk` block entirely on clean-history files so the badge column stays
 * empty by default.
 */
export interface PlaybackFsFileRisk {
  reverted_count: number
  failed_count: number
  worked_count: number
  total_sessions: number
}

export interface PlaybackFsFileEntry {
  /** Reconstructed file content. Omitted when `include_content=false`. */
  content?: string
  /** UTF-8 byte length of the reconstructed content. */
  byte_count: number
  /** Timestamp of the tool call that last touched this file (<= snapshot). */
  last_modified_ts: string | null
  /** Ordered "Tool#N" labels of every replayed operation, e.g. `Read#0, Edit#0`. */
  operations_applied: string[]
  /**
   * `true` when we observed a Read or Write that fully seeded the content
   * before any Edit. `false` when reconstruction is from edit deltas only
   * (no prior snapshot of the file body).
   */
  reconstruction_complete: boolean
  /** Risk badge data — see {@link PlaybackFsFileRisk}. Absent on clean-history files. */
  risk?: PlaybackFsFileRisk
}

export interface PlaybackFsSnapshotResponse {
  session_id: string
  /** The cutoff timestamp echoed back (whatever the caller passed). */
  snapshot_ts: string
  files: Record<string, PlaybackFsFileEntry>
  /**
   * Human-readable notes about partial reconstructions or skipped edits
   * (e.g. "Edit#3 old_string did not match — substitution skipped").
   */
  warnings: string[]
}

// ---------------------------------------------------------------------------
// Live observability — Spec 13. Mirrors python-legacy: services/live.py and
// the SSE wire format in python-legacy: routes/live.py.
// ---------------------------------------------------------------------------

export interface LiveBurnSnapshot {
  window_minutes: number
  window_cost: number
  per_minute: number
  per_hour: number
  today_cost: number
  month_to_date: number
  projected_month_end: number
  ts: string
}

export interface LiveToolLatency {
  tool_name: string
  samples: number
  p50: number
  p95: number
  p99: number
}

export interface LiveWatermarks {
  event_id: number
  tool_call_id: number
}

export interface LiveWatcherStatus {
  running: boolean
}

export interface LiveStatsResponse {
  burn: LiveBurnSnapshot
  tool_latency: LiveToolLatency[]
  watermarks: LiveWatermarks
  watcher: LiveWatcherStatus
}

/** SSE event payloads — one per `event:` name the route emits. */
export interface LiveEventRowPayload {
  id: number
  ts: string
  project_id: number
  session_id: string
  model: string
  cost_usd: number
  input_tokens: number
  output_tokens: number
  cache_read_tokens: number
  cache_create_tokens: number
  cost_source: string
  project_slug: string | null
  project_name: string | null
}

export interface LiveToolCallRowPayload {
  id: number
  ts: string
  project_id: number
  session_id: string
  tool_name: string
  file_path: string | null
  byte_count: number | null
  call_index: number
  project_slug: string | null
  project_name: string | null
}

export type LiveSseMessage =
  | { type: 'ready'; ts: string;
      payload: { watermarks: LiveWatermarks; watcher: LiveWatcherStatus;
                 burn_interval_seconds: number } }
  | { type: 'event'; ts: string; payload: LiveEventRowPayload }
  | { type: 'tool_call'; ts: string; payload: LiveToolCallRowPayload }
  | { type: 'burn_tick'; ts: string; payload: LiveBurnSnapshot }


// ---------------------------------------------------------------------------
// Cross-session pattern mining — `GET /api/patterns` (campaign #6).
// Shapes mirror `reports/patterns.py` dataclasses; no dollar figures, so no
// currency conversion applies anywhere in this payload.
// ---------------------------------------------------------------------------

/** One "what resolved sessions did next" action, with how often it was next. */
export interface PatternResolutionHint {
  action: string
  count: number
}

/** Cross-session risk profile for one file — `reports/patterns.py::FileRisk`. */
export interface PatternFileRisk {
  path: string
  touch_count: number
  edit_count: number
  read_count: number
  touch_session_count: number
  failure_count: number
  failure_session_count: number
  /** failure sessions / touching sessions (0..1); null when touch history is untracked. */
  failure_rate: number | null
  interruption_count: number
  last_touch_ts: string | null
  last_failure_ts: string | null
  categories: Record<string, number>
  reason: string
}

/** A normalised error recurring across sessions — `reports/patterns.py::ErrorSignature`. */
export interface PatternErrorSignature {
  signature: string
  category: string
  count: number
  session_count: number
  resolved_session_count: number
  first_ts: string | null
  last_ts: string | null
  top_tools: string[]
  top_files: string[]
  resolution_hints: PatternResolutionHint[]
  example: string
  reason: string
}

/** Failing Bash calls grouped by command head — `reports/patterns.py::CommandCluster`. */
export interface PatternCommandCluster {
  command: string
  failure_count: number
  session_count: number
  categories: Record<string, number>
  last_failure_ts: string | null
  example: string
  reason: string
}

/** Full coding-health report — `reports/patterns.py::PatternsReport`. */
export interface PatternsReportData {
  window: { since: string; days: number }
  sources: { message_tool_mart: boolean }
  totals: {
    tool_call_count: number
    error_count: number
    attributed_error_count: number
    interruption_count: number
    interruption_session_count: number
    session_count: number
    sessions_with_failures: number
    files_touched: number
  }
  file_risk: PatternFileRisk[]
  error_signatures: PatternErrorSignature[]
  command_clusters: PatternCommandCluster[]
}

export interface PatternsResponse {
  project: string | null
  since: string
  dismissed: DismissedReminders
  report: PatternsReportData
}

/** What the hooks remind the agent of, by the names in `proactive_types`. */
export type ReminderType = 'failed-command' | 'file-risk'

/** What the agent is not told any more: whole types, and files of the report. */
export interface DismissedReminders {
  types: ReminderType[]
  files: string[]
}

/** `POST /api/patterns/dismiss`: one file, or without it all of the type. */
export interface Dismissal {
  type: ReminderType
  target_key?: string
}

// ---------------------------------------------------------------------------
// Campaign #7 — prescriptive cost. Mirrors `reports/prescribe.py` payloads
// served by GET /api/optimize/prescriptions and POST
// /api/optimize/claudemd-preview. All dollar fields arrive pre-converted to
// the active currency (same contract as /api/forks).
// ---------------------------------------------------------------------------

/** One "route work-type X to model Y" recommendation. Delta sign matches
 *  /api/whatif: `candidate − actual`, so negative = cheaper. */
export interface RoutingRecommendation {
  rec_id: 'downshift_low_reasoning' | 'downshift_short_output' | 'upshift_reasoning_quality' | string
  work_type: string
  from_model: string
  provider: string
  speed: string
  to_model: string
  to_label: string
  window_cost_usd: number
  candidate_window_cost_usd: number
  window_delta_usd: number
  /** Null when the window has no active days to extrapolate from. */
  estimated_monthly_delta_usd: number | null
  evidence: {
    events: number
    sessions: number
    days_active: number
    output_tokens: number
    reasoning_tokens: number
    reasoning_share: number
    avg_output_tokens_per_event: number
    /** Null when session_quality_metrics has no rows for this model. */
    avg_quality_score: number | null
    graded_sessions: number
  }
  rationale: string
  caveats: string[]
}

/** Per-model evidence row backing the recommendation cards. */
export interface RoutingModelRow {
  model: string
  provider: string
  speed: string
  events: number
  sessions: number
  days_active: number
  window_cost_usd: number
  output_tokens: number
  reasoning_tokens: number
  reasoning_share: number
  reasoning_attributed: boolean
  work_type: string
  avg_quality_score: number | null
  graded_sessions: number
}

export interface RoutingReport {
  recommendations: RoutingRecommendation[]
  models: RoutingModelRow[]
  observed_days: number
  monthly_factor: number | null
  caveats: string[]
}

/** One rationale entry of a CLAUDE.md slim preview (one slimming rule). */
export interface ClaudeMdRationaleEntry {
  rule: string
  summary: string
  tokens_saved: number
  estimated_savings_usd_per_session: number
  estimated_savings_usd_monthly: number
  detail: Record<string, unknown>
}

/** A slimmer-CLAUDE.md preview. The server NEVER writes the file — applying
 *  is copying/downloading `slimmed_text` client-side. */
export interface ClaudeMdPreview {
  file_label: string
  /** Present on GET /prescriptions previews (the scanned file's path). */
  source_path?: string
  changed: boolean
  preview_diff: string
  slimmed_text: string
  rationale: ClaudeMdRationaleEntry[]
  original_tokens: number
  slimmed_tokens: number
  tokens_saved: number
  estimated_savings_usd_per_session: number
  estimated_savings_usd_monthly: number
  sessions_per_month: number
  heuristic: string
}

export interface PrescriptionsResponse {
  scope: string
  project: string | null
  routing: RoutingReport
  claudemd_previews: ClaudeMdPreview[]
  currency: CurrencyInfo
}

export interface ClaudeMdPreviewResponse {
  preview: ClaudeMdPreview
  currency: CurrencyInfo
}

// ---------------------------------------------------------------------------
// Campaign #8 — worktree intelligence. Mirrors the payloads served by
// GET /api/worktrees and POST /api/worktrees/attribute. Cost fields arrive
// pre-converted to the active currency (same contract as /api/forks).
// ---------------------------------------------------------------------------

/** Prune verdict for one worktree. The scan is read-only against git; the
 *  verdict only ever gates *preview* commands — the tool never runs them. */
export type WorktreeVerdict = 'ACTIVE' | 'MERGED_SAFE_TO_PRUNE' | 'HAS_UNIQUE_WORK'

/** One detected worktree, with its attributed session/cost roll-up. */
export interface WorktreeInfo {
  path: string
  branch: string
  head: string
  parent_repo: string
  parent_slug: string
  dirty_count: number
  unique_commits: number
  age_days: number
  verdict: WorktreeVerdict
  /** Sessions attributed to this worktree's checkout. */
  sessions: number
  /** Already in the active display currency. */
  cost_usd: number
  /** PREVIEW-only shell commands (git worktree remove / git branch -D …).
   *  staxtrace never executes these — the user copies and runs them. */
  prune_commands: string[]
}

export interface WorktreesSummary {
  total: number
  safe_to_prune: number
  has_unique_work: number
  active: number
  /** Already in the active display currency. */
  attributed_cost_usd: number
}

export interface WorktreesResponse {
  scope: string
  worktrees: WorktreeInfo[]
  summary: WorktreesSummary
  scanned_at: string
}

/** POST /api/worktrees/attribute — count of records the attribution pass updated. */
export interface WorktreeAttributeResponse {
  updated: number
}

// ── Multi-device sync (#100 Phase 2 — the union read overlay) ───────────────
// Shapes mirror `python-legacy: routes/sync.py` exactly. Both endpoints are
// read-only and safe on a core install: `/api/sync/status` is a pure local
// read, and `/api/sync/overview` only runs the cross-device union on the opt-in
// `?scope=all-devices` path (the default returns a tiny not-merged stub).

/** One peer device from `sync_remote_devices` (empty until the first pull).
 *  Nullable columns are typed defensively — `alias`/`key_fingerprint` are set
 *  to NULL on first sight and populated later; timestamps come from upserts. */
export interface SyncPeer {
  remote_device_uuid: string
  alias: string | null
  key_fingerprint: string | null
  first_seen: string | null
  last_seen: string | null
  last_generation: number
}

/** GET /api/sync/status — local sync config + known peers + availability.
 *  Works whether sync is on or off; never touches the network. */
export interface SyncAuto {
  every_minutes: number
  /** Months before the current one that stay in the bucket; null for all. */
  keep_months: number | null
  tried_at: string | null
  succeeded_at: string | null
  /** Why the last round failed, or null. */
  error: string | null
}

export interface SyncStatus {
  enabled: boolean
  device_uuid: string | null
  fingerprint: string | null
  bucket_url: string | null
  endpoint_url: string | null
  shard_count: number
  pending: string[]
  pending_count: number
  last_push_ts: string | null
  /** `stax sync auto`, or null while that is off. */
  auto: SyncAuto | null
  peers: SyncPeer[]
  peer_count: number
  /** Total rows landed across every `<mart>_remote` table (0 ⇒ nothing pulled). */
  remote_rows: number
  /** True only when sync is enabled AND cross-device rows exist — the FE gates
   *  the all-devices view on this flag. */
  all_devices_available: boolean
  scanned_at: string
}

/** Merged totals across every contributing device (cost pre-converted). */
export interface SyncTotals {
  cost_usd: number
  input_tokens: number
  output_tokens: number
  cache_read: number
  cache_create: number
  message_count: number
  /** Deduped unique sessions across devices (a session never spans machines). */
  session_count: number
}

/** One point on the merged per-day cost/token/message trend. */
export interface SyncByDay {
  day: string
  cost_usd: number
  input_tokens: number
  output_tokens: number
  message_count: number
}

/** Merged per-project totals at the stable `(provider, slug)` grain. */
export interface SyncByProject {
  provider: string
  slug: string
  display_name: string | null
  first_ts: string | null
  last_ts: string | null
  total_messages: number
  total_sessions: number
  total_input_tokens: number
  total_output_tokens: number
  total_cache_read: number
  total_cache_create: number
  total_cost_usd: number
}

/** Merged per-provider-day roll-up (additive measures are exact). */
export interface SyncByProviderDay {
  day: string
  provider: string
  cost_usd: number
  message_count: number
  session_count: number
  project_count: number
}

/** Per-contributing-device breakdown (this device + each pulled peer). */
export interface SyncDevice {
  device_uuid: string
  alias: string | null
  is_local: boolean
  projects: number
  cost_usd: number
}

/** GET /api/sync/overview default / sync-off — a minimal not-merged stub; no
 *  union query runs. Discriminated from the merged payload by `merged: false`. */
export interface SyncOverviewStub {
  scope: 'this-device'
  merged: false
  sync_enabled: boolean
  hint: string
}

/** GET /api/sync/overview?scope=all-devices (sync enabled) — the
 *  `local UNION ALL <mart>_remote` roll-up. Cost figures are pre-converted into
 *  the active currency, matching every other cost endpoint's contract. */
export interface SyncOverviewMerged {
  scope: 'all-devices'
  merged: true
  sync_enabled: true
  totals: SyncTotals
  by_day: SyncByDay[]
  by_project: SyncByProject[]
  by_provider_day: SyncByProviderDay[]
  devices: SyncDevice[]
  merge_warnings: number
  currency: CurrencyInfo
  generated_at: string
}

/** GET /api/sync/overview — discriminated on `merged`. */
export type SyncOverview = SyncOverviewStub | SyncOverviewMerged
