import { useEffect } from 'react'
import { describeError } from '../../api/client'
import { cancelTransfer, getServerJobs, refreshServerJobs, resolveTransfer, serverJobsLoaded, subscribeServerJobs } from '../transfers/server'
import { publishChange } from './changes'
import { useConflictResolver, useNotices } from './FileOpsProvider'
import { startServerConflicts } from './serverConflicts'
import { startServerJobChanges } from './serverChanges'

/**
 * Looks after copies and moves between nodes, which run on the hub: asks about their name
 * conflicts (the hub can't ask by itself) and tells the open folder views when items land.
 * Renders nothing; mounted once inside FileOpsProvider.
 */
export function ServerConflicts() {
  const resolver = useConflictResolver()
  const notices = useNotices()
  useEffect(
    () =>
      startServerConflicts({
        getJobs: getServerJobs,
        subscribe: subscribeServerJobs,
        resolver,
        resolve: resolveTransfer,
        cancel: cancelTransfer,
        refresh: refreshServerJobs,
        onError: (e) => notices.error(`Couldn't send your answer. ${describeError(e)}`),
      }),
    [resolver, notices],
  )
  useEffect(() => startServerJobChanges({ getJobs: getServerJobs, subscribe: subscribeServerJobs, publish: publishChange, loaded: serverJobsLoaded }), [])
  return null
}
