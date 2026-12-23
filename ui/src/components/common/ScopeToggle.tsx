export type Scope = 'project' | 'all'

const SCOPES: { id: Scope; label: string }[] = [
  { id: 'project', label: 'This project' },
  { id: 'all', label: 'All projects' },
]

/** On a project's page: whether a report covers the project or the whole store. */
export default function ScopeToggle({ scope, onChange }: { scope: Scope; onChange: (scope: Scope) => void }) {
  return (
    <div
      className="inline-flex rounded-md border border-gray-200 dark:border-gray-700 overflow-hidden"
      role="group"
      aria-label="Projects covered"
    >
      {SCOPES.map((s) => (
        <button
          key={s.id}
          type="button"
          onClick={() => onChange(s.id)}
          aria-pressed={s.id === scope}
          className={`px-3 py-1.5 text-xs font-medium transition-colors ${
            s.id === scope
              ? 'bg-indigo-500/10 text-indigo-600 dark:text-indigo-400'
              : 'bg-white dark:bg-gray-900 text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
          }`}
        >
          {s.label}
        </button>
      ))}
    </div>
  )
}
