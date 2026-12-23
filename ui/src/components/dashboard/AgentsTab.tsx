/**
 * Agents tab — the agents a session worked with: its teammates in an agent team
 * and the sub-agents it started.
 *
 * Two panes: on the left the sessions and the agents of the chosen one, on the
 * right one agent with what it was asked, its model and its cost.
 *
 * `?session=<lead>&agent=<sub>` keeps the choice, so a view can be shared.
 * j/k or ↑/↓ go through the agents.
 */

import { useEffect, useMemo, useState, useCallback, useRef } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  IconArrowRight,
  IconCoin,
  IconHierarchy3,
  IconRobot,
  IconUser,
  IconClock,
  IconHash,
  IconMessage,
  IconChevronRight,
} from '@tabler/icons-react'

import {
  listAgentTeams,
  getAgentTeam,
  readAgentTeamSelection,
  writeAgentTeamSelection,
} from '../../services/api'
import { formatCost, formatModelName, formatNumber } from '../../services/format'
import { formatProjectName } from '../../services/nameMode'
import { openTranscript } from '../../services/navigation'
import LoadingSpinner from '../common/LoadingSpinner'
import EmptyState from '../common/EmptyState'
import type { AgentTeamGraph, AgentTeamMember } from '../../types/api'

// ── helpers ────────────────────────────────────────────────────────────────

function fmtTs(iso: string | null): string {
  if (!iso) return '—'
  try {
    return new Date(iso).toLocaleString(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    })
  } catch {
    return iso
  }
}

function shortId(id: string | null | undefined, n = 8): string {
  if (!id) return '—'
  return id.length > n ? `${id.slice(0, n)}…` : id
}

function totalCost(graph: AgentTeamGraph): number {
  return graph.agents.reduce((sum, agent) => sum + agent.cost_usd, graph.lead.cost_usd)
}

function leadLabel(graph: AgentTeamGraph): string {
  return graph.team_name ? 'Team lead' : 'Main session'
}

// ── component ──────────────────────────────────────────────────────────────

interface AgentsTabProps {
  projectName?: string
}

export default function AgentsTab({ projectName }: AgentsTabProps = {}) {
  // Read initial selection from URL so a refresh / shared link restores
  // the open team + selected agent.
  const initialSelection = readAgentTeamSelection(
    typeof window !== 'undefined' ? window.location.search : '',
  )
  const [selectedSession, setSelectedSession] = useState<string | null>(
    initialSelection.session,
  )
  const [selectedAgent, setSelectedAgent] = useState<string | null>(
    initialSelection.agent,
  )

  // Keep the choice in the URL, without a history entry for each.
  useEffect(() => {
    if (typeof window === 'undefined') return
    const { pathname, search, hash } = window.location
    const next = writeAgentTeamSelection(search, {
      session: selectedSession,
      agent: selectedAgent,
    })
    if (next !== search) {
      window.history.replaceState({}, '', `${pathname}${next}${hash}`)
    }
  }, [selectedSession, selectedAgent])

  const teamsQuery = useQuery({
    queryKey: ['agent-teams', 'list', projectName ?? '__all__'],
    queryFn: () => listAgentTeams(50, projectName ?? null),
  })

  const graphQuery = useQuery({
    queryKey: ['agent-teams', 'graph', selectedSession],
    queryFn: () => getAgentTeam(selectedSession!),
    enabled: !!selectedSession,
  })

  const teams = teamsQuery.data?.teams ?? []
  const graph = graphQuery.data ?? null

  // If the user opens the tab with an unknown ?session= param (or the
  // backing session was deleted between sessions), fall back to the
  // first available team rather than rendering an error pane.
  useEffect(() => {
    if (!selectedSession && teams.length > 0) {
      setSelectedSession(teams[0]!.session_id)
    }
  }, [teams, selectedSession])

  // Resolve the active agent (lead vs sub) from the graph + URL state.
  // When `selectedAgent === null`, the lead pane renders. When it points
  // at a sub-agent's session_id, the sub pane renders. Anything else
  // (stale id) falls back to the lead.
  const activeMember: AgentTeamMember | null = useMemo(() => {
    if (!graph) return null
    if (!selectedAgent) return graph.lead
    return graph.agents.find(a => a.session_id === selectedAgent) ?? graph.lead
  }, [graph, selectedAgent])

  // Keyboard nav (j/k or ↑/↓) between siblings in the agents list.
  const containerRef = useRef<HTMLDivElement | null>(null)
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (!graph) return
      const all: AgentTeamMember[] = [graph.lead, ...graph.agents]
      const idx = all.findIndex(m =>
        selectedAgent ? m.session_id === selectedAgent : m.is_lead,
      )
      if (idx < 0) return
      let next = idx
      if (e.key === 'j' || e.key === 'ArrowDown') next = Math.min(all.length - 1, idx + 1)
      else if (e.key === 'k' || e.key === 'ArrowUp') next = Math.max(0, idx - 1)
      else return
      e.preventDefault()
      const target = all[next]!
      setSelectedAgent(target.is_lead ? null : target.session_id)
    },
    [graph, selectedAgent],
  )

  // ── render ───────────────────────────────────────────────────────────

  if (teamsQuery.isLoading) {
    return <LoadingSpinner message="Loading agents..." />
  }

  if (teamsQuery.error) {
    return (
      <div className="p-4 text-sm text-red-600 dark:text-red-400">
        Failed to load agents:{' '}
        {teamsQuery.error instanceof Error ? teamsQuery.error.message : 'Unknown error'}
      </div>
    )
  }

  if (teams.length === 0) {
    return (
      <EmptyState
        icon={<IconHierarchy3 size={40} />}
        title="No agents yet"
        description="A session that starts sub-agents or leads an agent team shows up here."
      />
    )
  }

  return (
    <div
      ref={containerRef}
      onKeyDown={handleKeyDown}
      tabIndex={0}
      className="grid grid-cols-1 lg:grid-cols-12 gap-4 outline-none"
      data-testid="agents-tab"
    >
      {/* Left rail — team picker + dependency tree */}
      <aside className="lg:col-span-5 xl:col-span-4 space-y-3">
        <div className="text-xs uppercase tracking-wider text-gray-500 dark:text-gray-400 px-1">
          Sessions with agents
        </div>
        <div className="space-y-1">
          {teams.map(t => {
            const isActive = t.session_id === selectedSession
            return (
              <button
                key={t.session_id}
                onClick={() => {
                  setSelectedSession(t.session_id)
                  setSelectedAgent(null)
                }}
                className={`w-full text-left px-3 py-2 rounded-md border transition-colors ${
                  isActive
                    ? 'border-indigo-400 bg-indigo-50 dark:bg-indigo-900/20'
                    : 'border-gray-200 dark:border-gray-800 hover:border-gray-300 dark:hover:border-gray-700'
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-medium text-sm text-gray-800 dark:text-gray-200 truncate">
                    {t.team_name ?? t.title ?? shortId(t.session_id)}
                  </span>
                  <span
                    className="text-xs text-gray-500 flex items-center gap-1 flex-shrink-0"
                    title={`${formatNumber(t.agent_count)} agents`}
                  >
                    <IconRobot size={12} />
                    {formatNumber(t.agent_count)}
                  </span>
                </div>
                <div className="text-xs text-gray-500 mt-0.5 truncate">
                  {projectName ? shortId(t.session_id) : formatProjectName(t.project_display_name)} · {fmtTs(t.last_ts)}
                </div>
              </button>
            )
          })}
        </div>

        {/* Dependency tree for the selected team */}
        {selectedSession && graph && (
          <div className="pt-2">
            <div className="text-xs uppercase tracking-wider text-gray-500 dark:text-gray-400 px-1">
              {formatNumber(graph.agents.length)} agents · {formatCost(totalCost(graph))} in all
            </div>
            <div className="mt-2 space-y-1" role="tree">
              <AgentRow
                name={leadLabel(graph)}
                member={graph.lead}
                isSelected={!selectedAgent}
                indent={0}
                onClick={() => setSelectedAgent(null)}
              />
              {graph.agents.map(agent => (
                <AgentRow
                  key={agent.session_id}
                  name={agent.agent_name}
                  member={agent}
                  isSelected={selectedAgent === agent.session_id}
                  indent={agent.parent_session_id === graph.lead.session_id ? 1 : 2}
                  onClick={() => setSelectedAgent(agent.session_id)}
                />
              ))}
            </div>
          </div>
        )}
        {selectedSession && graphQuery.isLoading && (
          <div className="text-xs text-gray-500 px-1">Loading its agents…</div>
        )}
      </aside>

      {/* Right pane — agent detail */}
      <section className="lg:col-span-7 xl:col-span-8">
        {!selectedSession ? (
          <EmptyState
            title="Pick a session on the left"
            description="Each one started sub-agents or led an agent team."
          />
        ) : graphQuery.error ? (
          <div className="p-4 text-sm text-red-600 dark:text-red-400">
            Failed to load its agents:{' '}
            {graphQuery.error instanceof Error
              ? graphQuery.error.message
              : 'Unknown error'}
          </div>
        ) : !graph ? (
          <LoadingSpinner message="Loading its agents..." />
        ) : (
          <AgentDetailPane graph={graph} member={activeMember!} />
        )}
      </section>
    </div>
  )
}

// ── sub-components ─────────────────────────────────────────────────────────

interface AgentRowProps {
  name: string
  member: AgentTeamMember
  isSelected: boolean
  indent: number
  onClick: () => void
}

function AgentRow({ name, member, isSelected, indent, onClick }: AgentRowProps) {
  return (
    <button
      onClick={onClick}
      role="treeitem"
      aria-selected={isSelected}
      className={`w-full text-left flex items-center gap-2 px-3 py-2 rounded-md border transition-colors ${
        isSelected
          ? 'border-indigo-400 bg-indigo-50 dark:bg-indigo-900/20'
          : 'border-transparent hover:bg-gray-100 dark:hover:bg-gray-800/50'
      }`}
      style={{ paddingLeft: `${0.75 + indent * 1}rem` }}
      data-agent-id={member.session_id}
    >
      {indent > 0 && (
        <IconChevronRight size={12} className="text-gray-400 flex-shrink-0" />
      )}
      {member.is_lead ? (
        <IconUser size={14} className="text-indigo-500 flex-shrink-0" />
      ) : (
        <IconRobot size={14} className="text-gray-500 flex-shrink-0" />
      )}
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium text-gray-800 dark:text-gray-200 truncate">
            {name}
          </span>
          {member.agent_type && (
            <span className="text-[10px] text-gray-500 bg-gray-100 dark:bg-gray-800 px-1.5 py-0.5 rounded flex-shrink-0">
              {member.agent_type}
            </span>
          )}
        </div>
        <div className="text-xs text-gray-500 truncate">
          {member.message_count > 0
            ? `${formatNumber(member.message_count)} messages · ${formatCost(member.cost_usd)}`
            : 'no log stored'}
        </div>
      </div>
    </button>
  )
}

interface AgentDetailPaneProps {
  graph: AgentTeamGraph
  member: AgentTeamMember
}

const ROLES = { lead: '', teammate: 'Teammate', subagent: 'Sub-agent' }

function AgentDetailPane({ graph, member }: AgentDetailPaneProps) {
  const asked = member.spawn_prompt ?? member.first_user_prompt
  return (
    <div className="space-y-4">
      <header className="flex items-start justify-between gap-3 border-b border-gray-200 dark:border-gray-800 pb-3">
        <div className="min-w-0">
          <div className="text-xs uppercase tracking-wider text-gray-500">
            {[graph.team_name, formatProjectName(graph.project_display_name)].filter(Boolean).join(' · ')}
          </div>
          <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100 mt-0.5">
            {member.is_lead ? leadLabel(graph) : member.agent_name}
          </h2>
          <div className="text-xs text-gray-500 mt-0.5">
            {[
              ROLES[member.agent_role],
              member.agent_type,
              shortId(member.session_id, 16),
              member.parent_session_id && `started by ${shortId(member.parent_session_id, 16)}`,
            ]
              .filter(Boolean)
              .join(' · ')}
          </div>
        </div>
        {member.message_count > 0 && (
          <button
            onClick={() => openTranscript(member.session_id)}
            className="flex-shrink-0 flex items-center gap-1 text-xs px-3 py-1.5 rounded border border-gray-300 dark:border-gray-700 hover:border-gray-400 dark:hover:border-gray-600"
          >
            Open what it wrote <IconArrowRight size={12} />
          </button>
        )}
      </header>

      {graph.description && member.is_lead && (
        <p className="text-sm text-gray-700 dark:text-gray-300">{graph.description}</p>
      )}

      <div className="grid grid-cols-2 sm:grid-cols-5 gap-2">
        <Stat
          icon={<IconMessage size={14} />}
          label="Messages"
          value={formatNumber(member.message_count)}
        />
        <Stat
          icon={<IconCoin size={14} />}
          label={member.is_lead ? 'Cost without agents' : 'Cost'}
          value={formatCost(member.cost_usd)}
        />
        <Stat
          icon={<IconHash size={14} />}
          label="Model"
          value={member.model ? formatModelName(member.model) : '—'}
        />
        <Stat
          icon={<IconClock size={14} />}
          label="Started"
          value={fmtTs(member.first_ts)}
        />
        <Stat
          icon={<IconClock size={14} />}
          label="Ended"
          value={fmtTs(member.last_ts)}
        />
      </div>

      <div className="rounded-md border border-gray-200 dark:border-gray-800 p-3">
        <div className="text-xs uppercase tracking-wider text-gray-500 mb-1">
          {member.is_lead ? 'First prompt' : 'What it was asked'}
        </div>
        <div className="text-sm text-gray-800 dark:text-gray-200 whitespace-pre-wrap break-words max-h-[28rem] overflow-y-auto">
          {asked ?? <span className="italic text-gray-500">not recorded</span>}
        </div>
      </div>
    </div>
  )
}

interface StatProps {
  icon: React.ReactNode
  label: string
  value: string
}

function Stat({ icon, label, value }: StatProps) {
  return (
    <div className="rounded-md border border-gray-200 dark:border-gray-800 px-3 py-2">
      <div className="flex items-center gap-1.5 text-xs text-gray-500">
        {icon}
        {label}
      </div>
      <div className="text-sm font-medium text-gray-800 dark:text-gray-200 mt-0.5 truncate">
        {value}
      </div>
    </div>
  )
}
