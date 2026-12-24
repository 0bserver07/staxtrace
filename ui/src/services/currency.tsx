/**
 * The currency block of ``/api/cfg``, for every component that prints a cost.
 *
 * Costs are in US dollars. The block's ``warning`` is set when the settings
 * still name another currency; the provider shows it above the dashboard until
 * it is dismissed.
 */

import { createContext, useContext, useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { getCfg } from './api'
import type { CurrencyInfo } from '../types/api'

interface CurrencyContextValue {
  currency: CurrencyInfo | null
  isLoading: boolean
}

const Ctx = createContext<CurrencyContextValue | null>(null)

/**
 * Yellow banner shown above the app whenever ``currency.warning`` is set.
 * The user can dismiss it with the X; another warning shows again.
 */
function CurrencyWarningBanner({
  warning,
  onDismiss,
}: {
  warning: string
  onDismiss: () => void
}) {
  return (
    <div
      role="alert"
      className="bg-yellow-100 dark:bg-yellow-900/40 border-b border-yellow-300 dark:border-yellow-800 text-yellow-900 dark:text-yellow-100 text-sm px-4 py-2 flex items-start gap-3"
    >
      <span className="flex-1 leading-snug">{warning}</span>
      <button
        type="button"
        onClick={onDismiss}
        aria-label="Dismiss currency warning"
        className="ml-2 text-yellow-900/70 dark:text-yellow-100/70 hover:text-yellow-900 dark:hover:text-yellow-100 font-bold"
      >
        ×
      </button>
    </div>
  )
}

export function CurrencyProvider({ children }: { children: ReactNode }) {
  // The dismissed text, not a flag, so that another warning shows again.
  const [dismissedWarning, setDismissedWarning] = useState<string | null>(null)

  const cfgQuery = useQuery({
    queryKey: ['cfg'],
    queryFn: getCfg,
    // Settings rarely change, so moving between pages does not ask again.
    staleTime: 5 * 60_000,
  })

  const currency = cfgQuery.data?.currency ?? null
  const value: CurrencyContextValue = {
    currency,
    isLoading: cfgQuery.isLoading,
  }

  const warning = currency?.warning ?? null
  const showBanner = !!warning && warning !== dismissedWarning

  return (
    <Ctx.Provider value={value}>
      {showBanner && warning && (
        <CurrencyWarningBanner
          warning={warning}
          onDismiss={() => setDismissedWarning(warning)}
        />
      )}
      {children}
    </Ctx.Provider>
  )
}

export function useCurrency(): CurrencyContextValue {
  const v = useContext(Ctx)
  if (!v) {
    // Defensive default for tests / Storybook / any tree without the
    // provider wrapped — falls back to USD, never throws so a missing
    // provider degrades gracefully.
    return {
      currency: null,
      isLoading: false,
    }
  }
  return v
}
