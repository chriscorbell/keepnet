import { Database } from 'lucide-react'
import { useNow } from '../../ui/hooks'
import { Button } from '../../ui/Button'
import { IgnoreEditor } from './IgnoreEditor'
import { NodeIndexCard } from './NodeIndexCard'
import { useIndexData } from './useIndexData'
import './indexing.css'

/** The Admin page's indexing settings: per-node status, the ignore list and network mounts. */
export function IndexingSection() {
  const { status, settings, state, error, refresh, applySettings } = useIndexData()
  const now = useNow(5000)

  return (
    <section className="admin-section index-section" aria-labelledby="indexing-heading" data-testid="indexing-section">
      <h2 id="indexing-heading">
        <Database size={18} aria-hidden="true" /> Indexing
      </h2>
      <p className="muted small">
        Settings live on the hub and are pushed to the agents. A node indexes its files in the background, and the hub
        keeps the index so you can search and browse a node while it&rsquo;s offline.
      </p>

      {state === 'loading' && <p className="muted">Loading indexing status…</p>}
      {state === 'error' && (
        <div className="index-load-error" role="alert">
          <p className="form-error">Couldn&rsquo;t load indexing status. {error}</p>
          <Button size="sm" onClick={refresh}>
            Try again
          </Button>
        </div>
      )}
      {state === 'ready' && error && (
        <p className="form-error small" role="status">
          Couldn&rsquo;t refresh: {error}. Showing the last answer.
        </p>
      )}

      {status && (
        <>
          {status.nodes.length === 0 ? (
            <p className="muted">No nodes yet, so there is nothing to index.</p>
          ) : (
            <div className="index-cards">
              {status.nodes.map((n) => (
                <NodeIndexCard
                  key={n.node_id}
                  status={n}
                  settings={settings?.nodes.find((s) => s.node_id === n.node_id)}
                  now={now}
                  onSettings={applySettings}
                  onRefresh={refresh}
                />
              ))}
            </div>
          )}
        </>
      )}

      {settings && <IgnoreEditor settings={settings} onSaved={applySettings} />}
    </section>
  )
}
