import { Activity } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import { browseHref } from '../../api/urls'
import { formatDate } from '../../app/format'
import { parentPath } from '../../app/paths'
import type { AuditEntry } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import '../library/library.css'
import { useNodes } from '../nodes/nodes'
import * as api from './api'
import {
  actionLabel,
  buildQuery,
  GROUP_LABEL,
  PAGE_SIZE,
  parseLocation,
  type ActionGroup,
  type ActivityFilters,
  type ResultFilter,
} from './filters'
import './audit.css'

export const SEARCH_DEBOUNCE_MS = 300

function Target({ target }: { target: string }) {
  const loc = parseLocation(target)
  if (!loc) return <>{target || '—'}</>
  const dir = parentPath(loc.path)
  return (
    <Link href={browseHref(loc.node, dir)} title={`Open ${loc.node}:${dir}`}>
      {target}
    </Link>
  )
}

export default function AuditPage() {
  useDocumentTitle('Activity — Keepnet')
  const { nodes } = useNodes()
  const [group, setGroup] = useState<ActionGroup>('all')
  const [node, setNode] = useState('')
  const [result, setResult] = useState<ActivityFilters['result']>('all')
  const [typed, setTyped] = useState('')
  const [text, setText] = useState('')
  // The newest answer, tagged with the filters it answers. Older answers are ignored.
  const [answer, setAnswer] = useState<{ key: string; entries: AuditEntry[]; more: boolean; error: string | null } | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [moreError, setMoreError] = useState<string | null>(null)
  const latest = useRef('')

  // Typing waits for a pause before it asks the hub.
  useEffect(() => {
    const t = window.setTimeout(() => setText(typed), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(t)
  }, [typed])

  const filters: ActivityFilters = { group, node, result, text }
  const filterKey = JSON.stringify(filters)

  useEffect(() => {
    latest.current = filterKey
    const ac = new AbortController()
    api.listActivity(buildQuery(JSON.parse(filterKey) as ActivityFilters), ac.signal).then(
      (res) => {
        if (latest.current !== filterKey) return
        setMoreError(null)
        setAnswer({ key: filterKey, entries: res.entries, more: res.entries.length >= PAGE_SIZE, error: null })
      },
      (e: unknown) => {
        if (latest.current !== filterKey || ac.signal.aborted) return
        setAnswer({ key: filterKey, entries: [], more: false, error: describeError(e) })
      },
    )
    return () => ac.abort()
  }, [filterKey])

  // Until the answer for the current filters arrives, the previous rows stay (dimmed).
  const loading = answer?.key !== filterKey
  const entries = answer?.entries ?? []
  const more = answer?.more ?? false
  const error = moreError ?? answer?.error ?? null

  async function loadMore() {
    const last = entries[entries.length - 1]
    if (!last || !answer) return
    const key = filterKey
    setLoadingMore(true)
    try {
      const res = await api.listActivity(buildQuery(filters, last.id))
      if (latest.current !== key) return
      setMoreError(null)
      setAnswer((prev) =>
        prev && prev.key === key ? { ...prev, entries: [...prev.entries, ...res.entries], more: res.entries.length >= PAGE_SIZE } : prev,
      )
    } catch (e) {
      if (latest.current === key) setMoreError(describeError(e))
    } finally {
      setLoadingMore(false)
    }
  }

  const filtered = group !== 'all' || node !== '' || result !== 'all' || text.trim() !== ''

  return (
    <div className="page" data-testid="audit-page">
      <div className="lib-head">
        <h1>
          <Activity size={22} aria-hidden="true" />
          Activity
        </h1>
      </div>

      <div className="activity-filters" role="search" aria-label="Filter activity">
        <div className="field">
          <label htmlFor="act-group">What</label>
          <select id="act-group" value={group} onChange={(e) => setGroup(e.target.value as ActionGroup)}>
            {(Object.keys(GROUP_LABEL) as ActionGroup[]).map((g) => (
              <option key={g} value={g}>
                {GROUP_LABEL[g]}
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor="act-node">Node</label>
          <select id="act-node" value={node} onChange={(e) => setNode(e.target.value)}>
            <option value="">All nodes</option>
            {nodes.map((n) => (
              <option key={n.id} value={n.name}>
                {n.name}
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor="act-result">Result</label>
          <select id="act-result" value={result} onChange={(e) => setResult(e.target.value as ResultFilter)}>
            <option value="all">All results</option>
            <option value="ok">OK</option>
            <option value="error">Errors</option>
          </select>
        </div>
        <div className="field grow">
          <label htmlFor="act-q">Search</label>
          <input id="act-q" type="search" placeholder="A path or a detail" value={typed} onChange={(e) => setTyped(e.target.value)} />
        </div>
      </div>

      {error && (
        <p className="form-error lib-error" role="alert">
          {error}
        </p>
      )}

      {answer === null ? (
        <div className="pane-center">
          <Spinner label="Loading activity" />
        </div>
      ) : !error && entries.length === 0 ? (
        <EmptyState icon={Activity} title={filtered ? 'Nothing matches' : 'Nothing recorded yet'} testId="audit-empty">
          <p>{filtered ? 'Try a wider filter.' : 'File changes, trash actions and sign-ins show up here.'}</p>
        </EmptyState>
      ) : (
        entries.length > 0 && (
          <div className="activity-scroll" aria-busy={loading}>
            <table className="activity-table" data-testid="activity-table">
              <thead>
                <tr>
                  <th>When</th>
                  <th>Action</th>
                  <th>Target</th>
                  <th>Result</th>
                  <th>Detail</th>
                </tr>
              </thead>
              <tbody>
                {entries.map((a) => (
                  <tr key={a.id} data-testid="activity-row">
                    <td className="activity-when" data-label="When">{formatDate(a.at_ms)}</td>
                    <td className="activity-action" title={a.action} data-label="Action">
                      {actionLabel(a.action)}
                    </td>
                    <td className="activity-target" data-label="Target">
                      <Target target={a.target} />
                    </td>
                    <td className="activity-result" data-label="Result">{a.result === 'ok' ? <span className="activity-ok">OK</span> : <span className="activity-error">{a.result}</span>}</td>
                    <td className="activity-detail" data-label="Detail">{a.detail || '—'}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )
      )}
      {more && (
        <Button className="activity-more" disabled={loadingMore || loading} onClick={() => void loadMore()}>
          {loadingMore ? 'Loading…' : 'Load more'}
        </Button>
      )}
    </div>
  )
}
