import { filesRead } from '../../services/api'
import { useEtlStatus } from '../../hooks/useEtlStatus'

/**
 * While the sessions written before the start are read, which takes minutes the
 * first time: how far it is, and that the numbers on the page still grow.
 */
export default function ReadingBanner() {
  const watcher = useEtlStatus().data?.watcher
  if (watcher?.doing !== 'reading' || !watcher.files) return null
  const share = Math.min(1, (watcher.files_read ?? 0) / watcher.files)
  return (
    <div
      role="status"
      className="rounded-lg border border-blue-300 dark:border-blue-800 bg-blue-50 dark:bg-blue-900/20 px-4 py-3 text-sm text-blue-800 dark:text-blue-300"
    >
      Reading your sessions: {filesRead(watcher)}. The numbers here grow until that is done.
      <div className="mt-2 h-1 rounded bg-blue-200 dark:bg-blue-900/60 overflow-hidden">
        <div className="h-full bg-blue-500" style={{ width: `${share * 100}%` }} />
      </div>
    </div>
  )
}
