import { useEffect, useState } from 'react'
import { describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import { formatDate } from '../../app/format'
import type { AuditEntry } from '../../proto/generated'
import { Button } from '../../ui/Button'

const PAGE_SIZE = 50

export function AuditTable() {
  const [entries, setEntries] = useState<AuditEntry[]>([])
  const [more, setMore] = useState(false)
  const [loaded, setLoaded] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let stale = false
    api
      .listAudit({ limit: PAGE_SIZE })
      .then((res) => {
        if (stale) return
        setEntries(res.entries)
        setMore(res.entries.length >= PAGE_SIZE)
        setLoaded(true)
      })
      .catch((e: unknown) => {
        if (stale) return
        setError(describeError(e))
        setLoaded(true)
      })
    return () => {
      stale = true
    }
  }, [])

  const loadMore = async () => {
    const last = entries[entries.length - 1]
    if (!last) return
    try {
      const res = await api.listAudit({ limit: PAGE_SIZE, before: last.id })
      setEntries((prev) => [...prev, ...res.entries])
      setMore(res.entries.length >= PAGE_SIZE)
      setError(null)
    } catch (e) {
      setError(describeError(e))
    }
  }

  return (
    <section className="admin-section" aria-labelledby="audit-heading">
      <h2 id="audit-heading">Recent activity</h2>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {loaded && !error && entries.length === 0 ? (
        <p className="muted">Nothing recorded yet.</p>
      ) : (
        <div className="table-wrap">
          <table className="data-table" data-testid="audit-table">
            <thead>
              <tr>
                <th>When</th>
                <th>Who</th>
                <th>Action</th>
                <th>Target</th>
                <th>Result</th>
                <th>Detail</th>
              </tr>
            </thead>
            <tbody>
              {entries.map((a) => (
                <tr key={a.id}>
                  <td>{formatDate(a.at_ms)}</td>
                  <td>{a.actor}</td>
                  <td>
                    <code>{a.action}</code>
                  </td>
                  <td>{a.target || '—'}</td>
                  <td>
                    <span className={`status-pill ${a.result === 'ok' ? 'is-online' : 'is-revoked'}`}>{a.result}</span>
                  </td>
                  <td className="muted">{a.detail || '—'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {more && (
        <Button onClick={() => void loadMore()}>Load more</Button>
      )}
    </section>
  )
}
