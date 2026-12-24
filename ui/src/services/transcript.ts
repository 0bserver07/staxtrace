/** Whose words a line of a stored session has, and what it says. */

type Line = Record<string, unknown>

// Lines that are nobody's words, left out of the conversation.
const NOISE_TYPES = new Set(['progress', 'file-history-snapshot', 'pr-link', 'queue-operation', 'last-prompt', 'system'])

export function isNoise(line: Line): boolean {
  return NOISE_TYPES.has(String(line.type ?? ''))
}

function isToolReturn(line: Line): boolean {
  // "user" messages that contain tool_result blocks are tool returns, not real prompts
  if (line.type !== 'user' && line.type !== 'human') return false
  const msg = line.message as Record<string, unknown> | undefined
  const content = msg?.content
  if (!Array.isArray(content)) return false
  return content.some((b: unknown) =>
    typeof b === 'object' && b !== null && (b as Record<string, unknown>).type === 'tool_result'
  )
}

export function getRole(line: Line): string {
  if (isToolReturn(line)) return 'tool_result'
  if (line.type === 'user' || line.type === 'human') return 'human'
  if (line.type === 'assistant') return 'assistant'
  return String(line.type ?? 'unknown')
}

export function getContent(line: Line): string {
  // Claude JSONL structure: { type, message: { role, content, ... }, ... }
  const msg = line.message as Record<string, unknown> | undefined
  const body = msg?.content ?? line.content ?? line.summary

  if (typeof body === 'string') return body
  if (Array.isArray(body)) {
    const parts: string[] = []
    for (const block of body) {
      if (typeof block === 'string') { parts.push(block); continue }
      if (!block || typeof block !== 'object') continue
      const b = block as Record<string, unknown>
      if (b.type === 'text') parts.push(String(b.text ?? ''))
      else if (b.type === 'tool_use') parts.push(`**Tool: ${b.name}**\n\`\`\`json\n${JSON.stringify(b.input, null, 2)}\n\`\`\``)
      else if (b.type === 'tool_result') {
        const inner = b.content
        if (typeof inner === 'string') parts.push(inner)
        else if (Array.isArray(inner)) {
          for (const sub of inner) {
            if (typeof sub === 'string') parts.push(sub)
            else if (sub && typeof sub === 'object' && (sub as Record<string, unknown>).type === 'text')
              parts.push(String((sub as Record<string, unknown>).text ?? ''))
          }
        }
      }
    }
    return parts.join('\n')
  }
  return ''
}

/**
 * How many prompts and replies a session has. A tool's result comes in the
 * user's name but is no prompt, and a reply can take several lines.
 */
export function countTurns(lines: Line[]): { prompts: number; replies: number } {
  let prompts = 0
  const replies = new Set<unknown>()
  lines.forEach((line, i) => {
    if (isNoise(line)) return
    const role = getRole(line)
    if (role === 'assistant') replies.add((line.message as Line | undefined)?.id ?? i)
    else if (role === 'human') {
      const text = getContent(line).trim()
      if (text && !text.startsWith('[Request interrupted by user')) prompts++
    }
  })
  return { prompts, replies: replies.size }
}
