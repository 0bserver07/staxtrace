import { IconPlus, IconTrash } from '@tabler/icons-react'

interface ChatSessionSummary {
  id: string
  label: string
  updatedAt: Date
}

interface ChatSessionManagerProps {
  sessions: ChatSessionSummary[]
  currentSessionId: string | null
  onSwitch: (id: string) => void
  onNew: () => void
  onDelete: (id: string) => void
}

function formatDate(date: Date): string {
  return new Date(date).toLocaleDateString([], { month: 'short', day: 'numeric' })
}

export default function ChatSessionManager({
  sessions,
  currentSessionId,
  onSwitch,
  onNew,
  onDelete,
}: ChatSessionManagerProps) {
  return (
    <div className="border-b border-gray-200 dark:border-gray-800">
      <div className="flex items-center justify-between px-3 py-1.5">
        <span className="text-[10px] text-gray-500 uppercase tracking-wider">Conversations</span>
        <button
          onClick={onNew}
          className="p-0.5 text-gray-500 hover:text-blue-400 transition-colors"
          title="New conversation"
        >
          <IconPlus size={14} />
        </button>
      </div>
      {sessions.length > 0 && (
        <div className="max-h-24 overflow-auto px-1 pb-1 space-y-0.5">
          {sessions.map((session) => (
            <div
              key={session.id}
              className={`flex items-center gap-1 px-2 py-1 rounded text-xs cursor-pointer group ${
                session.id === currentSessionId
                  ? 'bg-gray-300 dark:bg-gray-700 text-gray-800 dark:text-gray-200'
                  : 'text-gray-600 dark:text-gray-400 hover:bg-gray-200 dark:hover:bg-gray-800 hover:text-gray-700 dark:hover:text-gray-300'
              }`}
              onClick={() => onSwitch(session.id)}
            >
              <span className="flex-1 truncate" title={session.label}>{session.label}</span>
              <span className="text-[10px] text-gray-600 dark:text-gray-400 shrink-0">{formatDate(session.updatedAt)}</span>
              <button
                onClick={(e) => {
                  e.stopPropagation()
                  onDelete(session.id)
                }}
                className="p-0.5 text-gray-600 dark:text-gray-400 hover:text-red-400 opacity-0 group-hover:opacity-100 transition-all shrink-0"
                title="Delete this conversation"
              >
                <IconTrash size={12} />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
