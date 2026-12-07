import { ArrowUp, ChevronRight, Folder, FolderPlus } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { describeError, isApiError, type ApiError } from '../../api/client'
import * as api from '../../api/endpoints'
import { baseName, joinPath } from '../../app/paths'
import type { FileEntry, ListResponse } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import { writeBlockReason } from '../fileops/permissions'
import { useFileOps } from '../fileops/useFileOps'
import { useNodeList } from '../nodes/nodes'
import { newFolderName, validateName } from './newFolder'
import { folderRows, nodeChoiceReason, pickerBlockReason, pickerCrumbs, pickerParent, type PickerOp } from './picker'

interface Props {
  op: PickerOp
  /** The node and folder the entries are in. */
  node: string
  dir: string
  entries: readonly FileEntry[]
  onClose: () => void
  /** The copy or move was started (the dialog closes). */
  onStarted: () => void
  /**
   * Asked when a destination is confirmed, before anything starts. Resolves false to keep the dialog
   * open and do nothing (a refused "discard unsaved changes?"); the picker itself changes nothing
   * until the answer is true.
   */
  beforeStart?: () => Promise<boolean>
}

type Listing = { key: string; data: ListResponse } | { key: string; error: ApiError }

/** The folders of one directory on one node, for the picker. */
function useFolders(node: string, dir: string, reloads: number) {
  const [result, setResult] = useState<Listing | null>(null)
  const key = `${node}\n${dir}`
  useEffect(() => {
    const ac = new AbortController()
    api
      .listDir(node, dir, ac.signal)
      .then((data) => setResult({ key, data }))
      .catch((e: unknown) => {
        if (ac.signal.aborted) return
        setResult({ key, error: isApiError(e) ? e : ({ code: 'internal', status: 0, message: String(e) } as ApiError) })
      })
    return () => ac.abort()
  }, [node, dir, key, reloads])
  const current = result?.key === key ? result : null
  if (!current) return { status: 'loading' as const, folders: [] as FileEntry[], names: [] as string[] }
  if ('error' in current) return { status: 'error' as const, error: current.error, folders: [] as FileEntry[], names: [] as string[] }
  return { status: 'ready' as const, folders: folderRows(current.data.entries), names: current.data.entries.map((e) => e.name) }
}

/**
 * "Copy to…" and "Move to…": choose a node, walk its folders, optionally make a new one, and
 * confirm with "Copy here" or "Move here". Everything the destination or source forbids is said
 * in plain words and turns the confirm button off.
 */
export function DestinationPicker({ op, node, dir, entries, onClose, onStarted, beforeStart }: Props) {
  const nodes = useNodeList()
  const fileOps = useFileOps()
  const [destNode, setDestNode] = useState(node)
  const [destDir, setDestDir] = useState(dir)
  const [reloads, setReloads] = useState(0)
  const [creating, setCreating] = useState<{ name: string; error: string | null; busy: boolean } | null>(null)

  const source = nodes.find((n) => n.name === node)
  const dest = nodes.find((n) => n.name === destNode)
  const listing = useFolders(destNode, destDir, reloads)
  const verb = op === 'copy' ? 'Copy' : 'Move'
  const parent = pickerParent(destDir)
  const crumbs = useRef<HTMLElement>(null)
  // A deep path scrolls sideways inside the bar; keep the current folder in view.
  useEffect(() => {
    const el = crumbs.current
    if (el) el.scrollLeft = el.scrollWidth
  }, [destNode, destDir])

  const blocked = pickerBlockReason({ op, source, sourceDir: dir, entries, dest, destDir })
  const reason = blocked ?? (listing.status === 'error' ? `Can't open this folder. ${describeError(listing.error)}` : null)
  const summary = entries.length === 1 ? `“${entries[0]!.name}”` : `${entries.length} items`

  const chooseNode = (name: string) => {
    if (name === destNode) return
    setDestNode(name)
    // Staying in the same folder is the usual wish on the same node; another node starts at its root.
    setDestDir(name === node ? dir : '/')
    setCreating(null)
  }

  const go = (path: string) => {
    setDestDir(path)
    setCreating(null)
  }

  const names = listing.names
  const writeReason = writeBlockReason(dest, destDir)

  const startCreate = () => setCreating({ name: newFolderName(names), error: null, busy: false })
  const create = useCallback(async () => {
    if (!creating || creating.busy) return
    const problem = validateName(creating.name, names, '')
    if (problem) {
      setCreating({ ...creating, error: problem })
      return
    }
    setCreating({ ...creating, busy: true, error: null })
    try {
      const made = await fileOps.mkdir(destNode, destDir, creating.name)
      setCreating(null)
      setDestDir(joinPath(destDir, made.name))
    } catch (e) {
      setCreating((c) => (c ? { ...c, busy: false, error: describeError(e) } : c))
      setReloads((n) => n + 1)
    }
  }, [creating, names, fileOps, destNode, destDir])

  // A second press while the question is open must not ask again or start twice.
  const starting = useRef(false)
  const confirm = async () => {
    if (reason || starting.current) return
    starting.current = true
    try {
      if (beforeStart && !(await beforeStart())) return
    } finally {
      starting.current = false
    }
    onStarted()
    void fileOps.transfer(op, node, entries, destDir, destNode)
  }

  return (
    <Dialog
      title={`${verb} to`}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={reason !== null} onClick={() => void confirm()}>
            {verb} here
          </Button>
        </>
      }
    >
      <div className="picker">
        <p className="picker-summary">
          {verb} {summary} from <strong>{node}</strong>
          {dir !== '/' ? `, ${baseName(dir)}` : ''}:
        </p>
        <label className="picker-field">
          <span>Node</span>
          <select aria-label="Destination node" value={destNode} onChange={(e) => chooseNode(e.target.value)}>
            {nodes.map((n) => {
              const why = nodeChoiceReason(source, n)
              return (
                <option key={n.name} value={n.name} disabled={why !== null && n.name !== destNode}>
                  {why ? `${n.name} (${why})` : n.name}
                </option>
              )
            })}
          </select>
        </label>
        <nav className="picker-crumbs" aria-label="Destination folder" ref={crumbs}>
          {pickerCrumbs(destNode, destDir).map((c, i, all) => (
            <span key={c.path} className="picker-crumb">
              {i > 0 && <ChevronRight size={14} aria-hidden="true" />}
              <button type="button" aria-current={i === all.length - 1 ? 'page' : undefined} onClick={() => go(c.path)}>
                {c.label}
              </button>
            </span>
          ))}
        </nav>
        <div className="picker-list" role="group" aria-label="Folders" aria-busy={listing.status === 'loading'}>
          {parent !== null && (
            <button type="button" className="picker-row" onClick={() => go(parent)}>
              <ArrowUp size={18} aria-hidden="true" />
              <span className="picker-name">Up one level</span>
            </button>
          )}
          {listing.status === 'loading' && (
            <p className="picker-empty">
              Loading…
            </p>
          )}
          {listing.status === 'ready' && listing.folders.length === 0 && <p className="picker-empty">No folders here.</p>}
          {listing.folders.map((f) => (
            <button key={f.path} type="button" className="picker-row" onClick={() => go(f.path)}>
              <Folder size={18} className="cat-folder" aria-hidden="true" />
              <span className="picker-name">{f.name}</span>
              <ChevronRight size={16} aria-hidden="true" />
            </button>
          ))}
        </div>
        {creating ? (
          <form
            className="picker-new"
            onSubmit={(e) => {
              e.preventDefault()
              void create()
            }}
          >
            <input
              type="text"
              aria-label="New folder name"
              aria-invalid={creating.error !== null}
              value={creating.name}
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              enterKeyHint="done"
              onFocus={(e) => e.currentTarget.select()}
              onChange={(e) => setCreating({ ...creating, name: e.target.value, error: null })}
              data-autofocus
            />
            <Button type="submit" size="md" disabled={creating.busy}>
              Create
            </Button>
            <Button size="md" variant="ghost" onClick={() => setCreating(null)}>
              Cancel
            </Button>
          </form>
        ) : (
          <Button size="md" className="picker-new-btn" disabled={writeReason !== null} title={writeReason ?? 'Make a folder here'} onClick={startCreate}>
            <FolderPlus size={16} aria-hidden="true" />
            New folder
          </Button>
        )}
        {creating?.error && (
          <p className="picker-reason is-error" role="alert">
            {creating.error}
          </p>
        )}
        {reason && (
          <p className="picker-reason" role="status">
            {reason}
          </p>
        )}
      </div>
    </Dialog>
  )
}
