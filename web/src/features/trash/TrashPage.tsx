import { CloudOff, RotateCcw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { ApiError, describeError } from '../../api/client'
import { browseHref } from '../../api/urls'
import { formatDate, formatRelative, formatSize } from '../../app/format'
import { parentPath } from '../../app/paths'
import type { ErrorBody, NodeTrash, TrashItem } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useNow } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import { CategoryIcon } from '../browser/icons'
import { useChanges, notifyFolderChanged, notifyTrashChanged } from '../fileops/changes'
import { useConfirm, useNotices } from '../fileops/FileOpsProvider'
import '../library/library.css'
import * as api from './api'
import './trash.css'

type Load =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; nodes: NodeTrash[] }

const keyOf = (node: string, id: string) => `${node}\n${id}`
const itemError = (e: ErrorBody | undefined, fallback: string) => (e ? describeError(new ApiError(e.code, 0, e.message)) : fallback)
const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`

/** “a.txt”, “b.txt”, “c.txt” and 4 more: the first few names, so a confirmation says what it is about. */
export function nameList(names: readonly string[], shown = 3): string {
  const first = names.slice(0, shown).map((n) => `“${n}”`)
  const more = names.length - first.length
  if (more > 0) return `${first.join(', ')} and ${more} more`
  return first.length > 1 ? `${first.slice(0, -1).join(', ')} and ${first.at(-1)}` : (first[0] ?? '')
}

/** Whether the node's trash can be acted on right now, and if not, why. */
export function trashBlock(n: NodeTrash): string | null {
  if (!n.online) return 'offline — its trash stays on the node'
  if (n.error) return n.error.message || 'the node could not read its trash'
  if (!n.writable) return "this node's agent is too old for file changes. Update it to restore or delete."
  return null
}

export default function TrashPage() {
  useDocumentTitle('Trash — Keepnet')
  const now = useNow()
  const confirm = useConfirm()
  const notices = useNotices()
  const [load, setLoad] = useState<Load>({ status: 'loading' })
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set())
  const [busy, setBusy] = useState(false)
  const [reloads, setReloads] = useState(0)

  useEffect(() => {
    const ac = new AbortController()
    api.listTrash(ac.signal).then(
      (list) => {
        setLoad({ status: 'ready', nodes: list.nodes })
        // Forget selected items that are gone.
        const alive = new Set(list.nodes.flatMap((n) => n.items.map((i) => keyOf(n.node, i.id))))
        setSelected((s) => {
          const kept = [...s].filter((k) => alive.has(k))
          return kept.length === s.size ? s : new Set(kept)
        })
      },
      (e: unknown) => {
        if (ac.signal.aborted) return
        setLoad((prev) => (prev.status === 'ready' ? prev : { status: 'error', message: describeError(e) }))
      },
    )
    return () => ac.abort()
  }, [reloads])

  const reload = useCallback(() => setReloads((n) => n + 1), [])
  useChanges((c) => c.kind === 'trash', reload)

  const nodes = useMemo(() => (load.status === 'ready' ? load.nodes : []), [load])
  const visible = useMemo(() => nodes.filter((n) => n.items.length > 0 || !n.online || n.error), [nodes])

  const itemsByNode = useMemo(() => {
    const out = new Map<string, TrashItem[]>()
    for (const n of nodes) {
      const picked = n.items.filter((i) => selected.has(keyOf(n.node, i.id)))
      if (picked.length > 0) out.set(n.node, picked)
    }
    return out
  }, [nodes, selected])
  const selectedCount = [...itemsByNode.values()].reduce((sum, items) => sum + items.length, 0)

  const toggle = (node: string, id: string) =>
    setSelected((s) => {
      const next = new Set(s)
      const k = keyOf(node, id)
      if (next.has(k)) next.delete(k)
      else next.add(k)
      return next
    })
  const toggleNode = (n: NodeTrash, on: boolean) =>
    setSelected((s) => {
      const next = new Set(s)
      for (const i of n.items) {
        if (on) next.add(keyOf(n.node, i.id))
        else next.delete(keyOf(n.node, i.id))
      }
      return next
    })

  async function restore() {
    setBusy(true)
    let restored = 0
    const problems: string[] = []
    try {
      for (const [node, items] of itemsByNode) {
        try {
          const res = await api.restoreTrash(node, items.map((i) => i.id))
          const byId = new Map(items.map((i) => [i.id, i]))
          const folders = new Set<string>()
          for (const r of res.results) {
            if (r.status === 'done') {
              restored++
              folders.add(parentPath(r.entry?.path ?? byId.get(r.source)?.original_path ?? '/'))
            } else {
              const name = byId.get(r.source)?.name ?? r.source
              problems.push(`${name}: ${itemError(r.error, r.status)}`)
            }
          }
          for (const dir of folders) notifyFolderChanged(node, dir)
        } catch (e) {
          problems.push(`${node}: ${describeError(e)}`)
        }
        notifyTrashChanged(node)
      }
    } finally {
      setBusy(false)
    }
    if (restored > 0) notices.info(`Restored ${plural(restored, 'item', 'items')} ${restored === 1 ? 'to its original place' : 'to their original places'}.`)
    if (problems.length > 0) notices.error(`Couldn't restore ${plural(problems.length, 'item', 'items')}. ${problems.slice(0, 3).join(' ')}`)
  }

  async function purge() {
    const ok = await confirm({
      title: `Delete ${plural(selectedCount, 'item', 'items')} forever?`,
      body: `${nameList([...itemsByNode.values()].flatMap((items) => items.map((i) => i.name)))}. This can't be undone. The files are removed from the node's disk.`,
      confirmLabel: 'Delete forever',
      danger: true,
    })
    if (!ok) return
    setBusy(true)
    let purged = 0
    const problems: string[] = []
    try {
      for (const [node, items] of itemsByNode) {
        try {
          const res = await api.purgeTrash(node, items.map((i) => i.id))
          const byId = new Map(items.map((i) => [i.id, i]))
          for (const r of res.results) {
            if (r.status === 'done') purged++
            else problems.push(`${byId.get(r.source)?.name ?? r.source}: ${itemError(r.error, r.status)}`)
          }
        } catch (e) {
          problems.push(`${node}: ${describeError(e)}`)
        }
        notifyTrashChanged(node)
      }
    } finally {
      setBusy(false)
    }
    if (purged > 0) notices.info(`Deleted ${plural(purged, 'item', 'items')} forever.`)
    if (problems.length > 0) notices.error(`Couldn't delete ${plural(problems.length, 'item', 'items')}. ${problems.slice(0, 3).join(' ')}`)
  }

  async function empty(n: NodeTrash) {
    const ok = await confirm({
      title: `Empty the trash on ${n.node}?`,
      body: `${plural(n.items.length, 'item', 'items')} will be deleted forever (${nameList(n.items.map((i) => i.name))}). This can't be undone.`,
      confirmLabel: 'Empty trash',
      danger: true,
    })
    if (!ok) return
    setBusy(true)
    try {
      const res = await api.emptyTrash(n.node)
      notices.info(`Emptied the trash on ${n.node}: ${plural(res.purged, 'item', 'items')} deleted.`)
    } catch (e) {
      notices.error(`Couldn't empty the trash on ${n.node}. ${describeError(e)}`)
    } finally {
      setBusy(false)
      notifyTrashChanged(n.node)
    }
  }

  let body
  if (load.status === 'loading') {
    body = (
      <div className="pane-center">
        <Spinner label="Loading trash" />
      </div>
    )
  } else if (load.status === 'error') {
    body = (
      <EmptyState icon={Trash2} title="Can't load the trash" tone="error" testId="trash-error">
        <p>{load.message}</p>
        <Button variant="primary" onClick={reload}>
          Try again
        </Button>
      </EmptyState>
    )
  } else if (visible.length === 0) {
    body = (
      <EmptyState icon={Trash2} title="The trash is empty" testId="trash-empty">
        <p>Files you delete from a node wait here until you restore or delete them for good.</p>
      </EmptyState>
    )
  } else {
    body = visible.map((n) => {
      const block = trashBlock(n)
      const allOn = n.items.length > 0 && n.items.every((i) => selected.has(keyOf(n.node, i.id)))
      return (
        <section key={n.node} className="trash-node" aria-label={`Trash on ${n.node}`} data-testid="trash-node" data-node={n.node}>
          <div className="trash-node-head">
            <h2>
              {!n.online && <CloudOff size={16} aria-hidden="true" />}
              {n.node}
            </h2>
            <span className="muted">{n.items.length > 0 ? plural(n.items.length, 'item', 'items') : ''}</span>
            <div className="lib-actions">
              <Button size="sm" variant="danger" disabled={busy || block !== null || n.items.length === 0} onClick={() => void empty(n)}>
                Empty trash
              </Button>
            </div>
          </div>
          {block && (
            <p className={`trash-note${n.online ? ' lib-error' : ''}`} role={n.online ? 'alert' : undefined} data-testid="trash-block">
              {n.online ? `Can't use this node's trash: ${block}` : `${n.node} is ${block}.`}
            </p>
          )}
          {n.items.length > 0 && (
            <ul className="lib-list trash-list">
              <li className="lib-row is-head" aria-hidden="true">
                <span />
                <span>Name</span>
                <span>Original location</span>
                <span>Deleted</span>
                <span className="trash-size">Size</span>
              </li>
              <li className="lib-row is-head">
                <label className="trash-check">
                  <input
                    type="checkbox"
                    aria-label={`Select all items on ${n.node}`}
                    checked={allOn}
                    disabled={busy || block !== null}
                    onChange={(e) => toggleNode(n, e.target.checked)}
                  />
                </label>
                <span className="muted">Select all</span>
              </li>
              {n.items.map((item) => {
                const on = selected.has(keyOf(n.node, item.id))
                const where = parentPath(item.original_path)
                return (
                  <li key={item.id} className={`lib-row${on ? ' is-selected' : ''}`} data-testid="trash-item">
                    <label className="trash-check">
                      <input
                        type="checkbox"
                        aria-label={`Select ${item.name}`}
                        checked={on}
                        disabled={busy || block !== null}
                        onChange={() => toggle(n.node, item.id)}
                      />
                    </label>
                    <span className="trash-name" title={item.name}>
                      <CategoryIcon category={item.category} size={18} />
                      <span>{item.name}</span>
                    </span>
                    <span className="trash-where">
                      <Link href={browseHref(n.node, where)} title={`${n.node}:${where}`}>
                        {where}
                      </Link>
                    </span>
                    <span className="trash-when" title={formatDate(item.deleted_at_ms)}>
                      {formatRelative(item.deleted_at_ms, now)}
                    </span>
                    <span className="trash-size">{item.kind === 'dir' && item.size === 0 ? '—' : formatSize(item.size)}</span>
                  </li>
                )
              })}
            </ul>
          )}
        </section>
      )
    })
  }

  return (
    <div className="page" data-testid="trash-page">
      <div className="lib-head">
        <h1>
          <Trash2 size={22} aria-hidden="true" />
          Trash
        </h1>
      </div>
      {selectedCount > 0 && (
        <div className="trash-bar" role="toolbar" aria-label="Selected items">
          <span className="grow">{plural(selectedCount, 'item', 'items')} selected</span>
          <Button size="sm" disabled={busy} onClick={() => void restore()}>
            <RotateCcw size={14} aria-hidden="true" />
            Restore
          </Button>
          <Button size="sm" variant="danger" disabled={busy} onClick={() => void purge()}>
            Delete forever
          </Button>
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => setSelected(new Set())}>
            Clear selection
          </Button>
        </div>
      )}
      {body}
    </div>
  )
}
