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
  /** The machine the log is for. */
  node: string
  /** The wire path the log is for: rows about something inside it say which. */
  path: string
  state: ReturnType<typeof useActivity>
}

/** Who did it, in words: the owner is "You". */
function actorLabel(actor: string): string {
  return actor === 'owner' ? 'You' : actor
}

/** Separates the source from the destination in a transfer's target. */
const TRANSFER_ARROW = ' -> '

/**
 * What to say about a row's target besides the action: the part below `path` (`docs/a.txt`)
 * when it is inside, just its name when it is somewhere else (the old name of a renamed item),
 * and nothing when it is `path` itself.
 *
 * A copy or move between machines has a target like `node-a:/docs/a.txt -> node-b:/backup`.
 * On the source's own Activity (same machine, same path) the row says where it went
 * (`to node-b:/backup`); inside a folder that holds the source, the source's path below it; and
 * anywhere else (it was found by where it arrived) where it came from (`from node-a:/docs/a.txt`).
 */
export function relativeTarget(action: string, target: string, node: string, path: string): string {
  const base = path === '/' ? '/' : `${path}/`
  if (action.startsWith('transfer.')) {
    const at = target.indexOf(TRANSFER_ARROW)
    if (at >= 0) {
      const from = target.slice(0, at)
      const source = parseLocation(from)
      if (source?.node === node) {
        if (source.path === path) return `to ${target.slice(at + TRANSFER_ARROW.length)}`
        if (source.path.startsWith(base)) return source.path.slice(base.length)
      }
      return `from ${from}`
    }
  }
  const loc = parseLocation(target)
  if (!loc || loc.path === path) return ''
  return loc.path.startsWith(base) ? loc.path.slice(base.length) : baseName(loc.path)
}

function Row({ item, node, path, now }: { item: AuditEntry; node: string; path: string; now: number }) {
  const inside = relativeTarget(item.action, item.target, node, path)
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
export function ActivityList({ node, path, state }: Props) {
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
          <Row key={item.id} item={item} node={node} path={path} now={now} />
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
