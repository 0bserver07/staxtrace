import { useQuery } from '@tanstack/react-query'
import { EtlPipelineNotReadyError, getEtlStatus } from '../services/api'
import type { EtlStatusResponse } from '../types/api'

/** Something is under way whose progress is shown. */
function isBusy(status: EtlStatusResponse | undefined): boolean {
  return status?.health === 'syncing' || status?.current_job?.status === 'running'
}

/** GET /api/etl/status, asked again every 10 s, and every 2 s while it changes. */
export function useEtlStatus() {
  return useQuery({
    queryKey: ['etl-status'],
    queryFn: getEtlStatus,
    refetchInterval: (query) => (isBusy(query.state.data) ? 2_000 : 10_000),
    staleTime: 1_000,
    // An older server doesn't have it.
    retry: (failureCount, err) => !(err instanceof EtlPipelineNotReadyError) && failureCount < 2,
  })
}
