// What another model would have done at a point of a session.

import type { OllamaModel } from '../types/chat'

export interface ForkStep {
  name: string
  summary: string
  input: unknown
}

export interface ForkAnswer {
  model: string | null
  answer: string
  /** The tools it asked for. Those of a fork were not run. */
  calls: ForkStep[]
}

export interface SessionFork extends ForkAnswer {
  id: number
  session_id: string
  /** The last message the model read. */
  at_message: number
  reason: string
  asked_at: string
  seconds: number
  input_tokens: number
  output_tokens: number
  /** So many earlier steps were shortened to make it fit. */
  shortened: number
  /** It had no room to finish. */
  cut: boolean
  /** What the session did at this point. */
  session_did: (ForkAnswer & { first_message: number; last_message: number }) | null
}

async function fetchJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, init)
  if (!res.ok) {
    const text = await res.text().catch(() => '')
    throw new Error(`${res.status} ${res.statusText}${text ? `: ${text}` : ''}`)
  }
  return res.json()
}

const of = (sessionId: string) => `/api/playback/${encodeURIComponent(sessionId)}`

export async function getSessionForks(sessionId: string): Promise<SessionFork[]> {
  return (await fetchJson<{ forks: SessionFork[] }>(`${of(sessionId)}/forks`)).forks
}

/** Takes as long as the model needs. Aborting `signal` stops the model too. */
export async function forkSession(
  sessionId: string,
  atMessage: number,
  model: string,
  signal?: AbortSignal,
): Promise<SessionFork> {
  return fetchJson(`${of(sessionId)}/fork`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ at_message: atMessage, model }),
    signal,
  })
}

/** The forks in place of the reply that a message is a part of. */
export function forksAt(forks: SessionFork[], message: number): SessionFork[] {
  return forks.filter(
    ({ session_did: did }) => did && did.first_message <= message && message <= did.last_message,
  )
}

/** The models that answer in words and run on this computer. */
export function modelsHere(models: OllamaModel[]): string[] {
  return models
    .filter(({ name, remote_host, capabilities }) => {
      const tag = name.slice(name.lastIndexOf(':') + 1)
      const isElsewhere = Boolean(remote_host) || tag === 'cloud' || tag.endsWith('-cloud')
      const answers = capabilities ? capabilities.includes('completion') : !name.includes('embed')
      return answers && !isElsewhere
    })
    .map(({ name }) => name)
}

/** `$ pytest -q`, or the tool and what it was given. */
export function stepText({ name, input }: ForkStep): string {
  const command = (input as { command?: unknown } | null)?.command
  if (typeof command === 'string') return `$ ${command}`
  const given = Object.entries((input ?? {}) as Record<string, unknown>).map(([key, value]) =>
    `${key}: ${typeof value === 'string' ? value : JSON.stringify(value)}`,
  )
  return [name, ...given].join('\n  ')
}
