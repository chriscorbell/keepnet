import { Activity } from 'lucide-react'
import { formatDate, formatRelative } from '../../app/format'
import { baseName } from '../../app/paths'
import type { AuditEntry } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { useNow } from '../../ui/hooks'
import { Spinner } from '../../ui/Spinner'
import { actionLabel, parseLocation } from '../audit/filters'
import type { useActivity } from './useDetails'

interface Props {
  /** The wire path the log is for: rows about something inside it say which. */
  path: string
  state: ReturnType<typeof useActivity>
}

/** Who did it, in words: the owner is "You". */
function actorLabel(actor: string): string {
  return actor === 'owner' ? 'You' : actor
}

/**
 * What to say about a row's target besides the action: the part below `path` (`docs/a.txt`)
 * when it is inside, just its name when it is somewhere else (the old name of a renamed item),
 * and nothing when it is `path` itself.
 */
export function relativeTarget(target: string, path: string): string {
  const loc = parseLocation(target)
  if (!loc || loc.path === path) return ''
  const base = path === '/' ? '/' : `${path}/`
  return loc.path.startsWith(base) ? loc.path.slice(base.length) : baseName(loc.path)
}

function Row({ item, path, now }: { item: AuditEntry; path: string; now: number }) {
  const inside = relativeTarget(item.target, path)
  const failed = item.result !== 'ok'
  return (
    <li className="details-act-row" data-testid="details-activity-row">
      <div className="details-act-top">
        <span className="details-act-action" title={item.action}>
          {actionLabel(item.action)}
        </span>
        {failed && (
          <span className="details-act-failed" title={item.result}>
            Failed
          </span>
        )}
      </div>
      <div className="details-act-meta">
        <time dateTime={new Date(item.at_ms).toISOString()} title={formatDate(item.at_ms)}>
          {formatRelative(item.at_ms, now)}
        </time>
        <span aria-hidden="true">·</span>
        <span>{actorLabel(item.actor)}</span>
      </div>
      {inside && (
        <div className="details-act-target" title={item.target}>
          {inside}
        </div>
      )}
      {item.detail && <div className="details-act-detail">{item.detail}</div>}
    </li>
  )
}

/** The Activity tab: what happened to this path, newest first. */
export function ActivityList({ path, state }: Props) {
  const now = useNow()
  if (state.status === 'idle' || state.status === 'loading') {
    return (
      <div className="details-center">
        <Spinner label="Loading activity" />
      </div>
    )
  }
  if (state.status === 'error') {
    return (
      <div className="details-center">
        <p className="form-error" role="alert" data-testid="details-activity-error">
          {state.error}
        </p>
        <Button onClick={state.retry}>Try again</Button>
      </div>
    )
  }
  if (state.entries.length === 0) {
    return (
      <div className="details-empty" data-testid="details-activity-empty">
        <Activity size={22} aria-hidden="true" />
        <p>No recorded activity</p>
        <p className="muted">Changes made through Keepnet show up here.</p>
      </div>
    )
  }
  return (
    <>
      <ol className="details-act" aria-label="Activity" data-testid="details-activity-list">
        {state.entries.map((item) => (
          <Row key={item.id} item={item} path={path} now={now} />
        ))}
      </ol>
      {state.moreError && (
        <p className="form-error" role="alert">
          {state.moreError}
        </p>
      )}
      {state.more && (
        // aria-disabled, not disabled: a disabled button drops the keyboard focus out of the sheet.
        <Button
          className="details-more"
          aria-disabled={state.loadingMore}
          onClick={() => {
            if (!state.loadingMore) state.loadMore()
          }}
          data-testid="details-activity-more"
        >
          {state.loadingMore ? 'Loading…' : 'Load more'}
        </Button>
      )}
    </>
  )
}
