import { Download, Eye, FolderOpen, MoreVertical, Star, StarOff } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { baseName, parentPath } from '../../app/paths'
import type { FileEntry, NodeSummary, Pin } from '../../proto/generated'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useTapOpens } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Menu, type MenuItem } from '../../ui/Menu'
import { Spinner } from '../../ui/Spinner'
import { triggerDownload } from '../browser/download'
import type { EntryAction, EntryMenuItem } from '../browser/entryMenu'
import { CategoryIcon } from '../browser/icons'
import { fallbackEntry, itemKey, useRecentEntries } from '../home/recentEntries'
import { useNodes } from '../nodes/nodes'
import { useNotices } from '../fileops/FileOpsProvider'
import { QuickLook } from '../preview/QuickLook'
import { Thumb, useThumbExtensions, wantsThumb } from '../preview/Thumb'
import { recordRecent } from './api'
import { usePins } from './pins'
import { newestFirst, starredItem } from './starredItem'
import './library.css'

const keyOf = (p: Pin) => itemKey(p)

/** Why a row is dimmed, or null when it isn't. */
function reasonOf(p: Pin, node: NodeSummary | undefined, gone: boolean): string | null {
  if (gone) return `No longer on ${p.node}`
  if (!node) return `${p.node} was removed`
  if (!node.online) return node.revoked ? `${p.node} is revoked` : `${p.node} is offline`
  return null
}

interface RowProps {
  pin: Pin
  node: NodeSummary | undefined
  selected: boolean
  entry: FileEntry | null
  gone: boolean
  thumbs: ReadonlySet<string> | null
  tapOpens: boolean
  onSelect: (p: Pin) => void
  onOpen: (p: Pin) => void
  onRemove: (p: Pin) => void
}

function StarredRow({ pin, node, selected, entry, gone, thumbs, tapOpens, onSelect, onOpen, onRemove }: RowProps) {
  const root = useRef<HTMLLIElement>(null)
  const isDir = pin.kind === 'dir'
  const dir = parentPath(pin.path)
  const reason = reasonOf(pin, node, gone)
  const online = !!node?.online && !gone
  const icon = <CategoryIcon category={isDir ? 'folder' : pin.category} size={22} strokeWidth={1.5} />

  const menuItems: MenuItem[] = [
    { label: isDir ? 'Open' : 'Quick look', icon: isDir ? <FolderOpen size={16} aria-hidden="true" /> : <Eye size={16} aria-hidden="true" />, onSelect: () => onOpen(pin) },
    { label: 'Show in folder', icon: <FolderOpen size={16} aria-hidden="true" />, onSelect: () => navigate(browseHref(pin.node, dir)) },
  ]
  if (!isDir && online) {
    menuItems.push({
      label: 'Download',
      icon: <Download size={16} aria-hidden="true" />,
      onSelect: () => {
        triggerDownload(rawHref(pin.node, pin.path, { download: true }), pin.name)
        recordRecent(pin.node, pin.path, 'downloaded')
      },
    })
  }
  menuItems.push({ label: 'Remove from Starred', icon: <StarOff size={16} aria-hidden="true" />, onSelect: () => onRemove(pin) })

  const onClick = (e: MouseEvent) => {
    onSelect(pin)
    if (tapOpens && !e.shiftKey && !e.ctrlKey && !e.metaKey) onOpen(pin)
  }
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.altKey) {
      e.preventDefault()
      onSelect(pin)
      onOpen(pin)
    }
  }
  const onContextMenu = (e: MouseEvent) => {
    if (e.shiftKey) return
    e.preventDefault()
    onSelect(pin)
    root.current?.querySelector<HTMLButtonElement>('.menu-trigger')?.click()
  }

  return (
    <li
      ref={root}
      className={`lib-row starred-row${selected ? ' is-selected' : ''}${reason ? ' is-dim' : ''}`}
      data-testid="starred-row"
      data-node={pin.node}
      data-path={pin.path}
      data-kind={pin.kind}
      onContextMenu={onContextMenu}
    >
      <button
        type="button"
        className="starred-open"
        aria-pressed={selected}
        title={reason ? `${pin.node}:${pin.path}\n${reason}` : `${pin.node}:${pin.path}`}
        onClick={onClick}
        onDoubleClick={() => onOpen(pin)}
        onKeyDown={onKeyDown}
      >
        <span className="starred-thumb">
          {entry && wantsThumb(entry, thumbs) ? <Thumb node={pin.node} entry={entry} fallback={icon} /> : icon}
        </span>
        <span className="starred-text">
          <span className="starred-name">{pin.name}</span>
          <span className="starred-sub">{reason ?? `${pin.node} · ${baseName(dir) || '/'}`}</span>
        </span>
      </button>
      <span className="starred-node" title={pin.node}>
        {pin.node}
      </span>
      <Link
        href={browseHref(pin.node, dir)}
        className="starred-folder"
        title="Show in folder"
        aria-label={`Show ${pin.name} in its folder`}
        data-testid="starred-folder-link"
      >
        <FolderOpen size={14} aria-hidden="true" />
        <span>{baseName(dir) || pin.node}</span>
      </Link>
      <Menu className="starred-menu" label={`Actions for ${pin.name}`} align="end" trigger={<MoreVertical size={18} aria-hidden="true" />} items={menuItems} />
    </li>
  )
}

/** `/starred`: every starred folder and file, newest star first (folders and files mixed, as Drive does). */
export default function StarredPage() {
  useDocumentTitle('Starred — Keepnet')
  const { pins, status, unpin, toggle } = usePins()
  const { nodes } = useNodes()
  const notices = useNotices()
  const thumbs = useThumbExtensions()
  const tapOpens = useTapOpens()
  const list = useRef<HTMLUListElement>(null)

  const ordered = useMemo(() => newestFirst(pins), [pins])
  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  const [quickLook, setQuickLook] = useState(false)
  /** A file whose machine didn't answer a stat: the viewer still tries it with what the list knows. */
  const [unknownKey, setUnknownKey] = useState<string | null>(null)
  const guardRef = useRef<((action: () => void) => void) | null>(null)
  const guarded = useCallback((action: () => void) => (guardRef.current ? guardRef.current(action) : action()), [])

  const isOnline = useCallback((node: string) => nodes.find((n) => n.name === node)?.online ?? false, [nodes])
  // The viewer steps through the files, in the order of the page; the list is frozen while it is open.
  const [frozen, setFrozen] = useState<readonly Pin[] | null>(null)
  const rows = quickLook && frozen ? frozen : ordered
  const files = useMemo(() => rows.filter((p) => p.kind === 'file'), [rows])
  const entries = useRecentEntries(useMemo(() => ordered.filter((p) => p.kind === 'file').map(starredItem), [ordered]), isOnline)

  const selected = rows.find((p) => keyOf(p) === selectedKey) ?? null
  const selectedFile = selected?.kind === 'file' ? selected : null
  const fileIndex = selectedFile ? files.indexOf(selectedFile) : -1
  const selectedOnline = selectedFile ? isOnline(selectedFile.node) : false
  const selectedItem = selectedFile ? starredItem(selectedFile) : null

  const select = useCallback(
    (p: Pin) => {
      if (keyOf(p) === selectedKey) return
      guarded(() => setSelectedKey(keyOf(p)))
    },
    [guarded, selectedKey],
  )
  const open = useCallback(
    (p: Pin) => {
      if (p.kind === 'dir') {
        navigate(browseHref(p.node, p.path))
        return
      }
      if (entries.isGone(starredItem(p))) {
        notices.error(`${p.name} is no longer on ${p.node}.`)
        return
      }
      guarded(() => {
        setFrozen(ordered)
        setSelectedKey(keyOf(p))
        setQuickLook(true)
      })
    },
    [entries, guarded, notices, ordered],
  )
  const closeQuickLook = useCallback(() => {
    setQuickLook(false)
    setFrozen(null)
    window.requestAnimationFrame(() => {
      const row = list.current?.querySelector<HTMLElement>('.starred-row.is-selected .starred-open')
      row?.scrollIntoView?.({ block: 'nearest' })
      row?.focus({ preventScroll: true })
    })
  }, [])
  useEffect(() => {
    if (quickLook && selectedKey) list.current?.querySelector('.starred-row.is-selected')?.scrollIntoView?.({ block: 'nearest' })
  }, [quickLook, selectedKey])

  // The viewer needs the file as the machine has it now: ask when it isn't known yet, once per opening.
  const isKnown = selectedItem ? entries.entryOf(selectedItem) !== null : false
  const latest = useRef({ selectedItem, entries, notices })
  useEffect(() => {
    latest.current = { selectedItem, entries, notices }
  })
  useEffect(() => {
    const { selectedItem, entries, notices } = latest.current
    if (!quickLook || !selectedItem || !selectedOnline || isKnown) return
    const key = itemKey(selectedItem)
    let live = true
    void entries.resolve(selectedItem).then((found) => {
      if (!live) return
      if (found.status === 'gone') {
        notices.error(`${selectedItem.name} is no longer on ${selectedItem.node}.`)
        setQuickLook(false)
        setFrozen(null)
      } else if (found.status === 'unknown') setUnknownKey(key)
    })
    return () => {
      live = false
    }
  }, [quickLook, selectedKey, selectedOnline, isKnown])

  // The star went away under an open viewer (removed in another tab, or from the viewer's menu): it stays on the frozen list.
  if (quickLook && !selectedFile) {
    setQuickLook(false)
    setFrozen(null)
  }

  const step = useCallback(
    (delta: -1 | 1) => {
      const next = files[fileIndex + delta]
      if (next) setSelectedKey(keyOf(next))
    },
    [files, fileIndex],
  )

  const remove = useCallback(
    (p: Pin) => {
      void unpin(p.id)
      if (!quickLook) notices.info(`Removed “${p.name}” from Starred`)
    },
    [unpin, notices, quickLook],
  )

  // Arrow keys move between the rows; Escape closes the viewer.
  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
    const target = e.target instanceof Element ? e.target : null
    if (e.key === 'Escape') {
      if (quickLook) guarded(closeQuickLook)
      return
    }
    if (!target?.closest('.starred-open')) return
    const at = ordered.findIndex((p) => keyOf(p) === selectedKey)
    const here = target.closest<HTMLElement>('.starred-row')
    const index = here ? [...(list.current?.children ?? [])].indexOf(here) : at
    const jumps: Record<string, number> = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: ordered.length - 1 }
    const to = jumps[e.key]
    if (to === undefined) return
    e.preventDefault()
    const next = Math.max(0, Math.min(ordered.length - 1, to))
    const p = ordered[next]
    if (!p || next === index) return
    select(p)
    list.current?.querySelectorAll<HTMLElement>('.starred-open')[next]?.focus()
  }

  let body
  if (status === 'loading' && pins.length === 0) {
    body = (
      <div className="pane-center">
        <Spinner label="Loading starred items" />
      </div>
    )
  } else if (status === 'error' && pins.length === 0) {
    body = (
      <EmptyState icon={Star} title="Can't load Starred" tone="error" testId="starred-error">
        <p>The hub didn't answer. Reload the page to try again.</p>
      </EmptyState>
    )
  } else if (pins.length === 0) {
    body = (
      <EmptyState icon={Star} title="Nothing starred yet" testId="starred-empty">
        <p>Star a file or folder from its menu, or press S, to keep it one click away here and in the sidebar.</p>
      </EmptyState>
    )
  } else {
    body = (
      <ul ref={list} className="lib-list starred-list" data-testid="starred-list" aria-label="Starred" onKeyDown={onKeyDown}>
        {rows.map((p) => {
          const item = starredItem(p)
          return (
            <StarredRow
              key={p.id}
              pin={p}
              node={nodes.find((n) => n.name === p.node)}
              selected={keyOf(p) === selectedKey}
              entry={p.kind === 'file' ? entries.entryOf(item) : null}
              gone={p.kind === 'file' && entries.isGone(item)}
              thumbs={thumbs}
              tapOpens={tapOpens}
              onSelect={select}
              onOpen={open}
              onRemove={remove}
            />
          )
        })}
      </ul>
    )
  }

  // By machine and path, not by id: the frozen row's id is stale once the item was unstarred and starred again.
  const starredNow = selectedFile ? pins.some((p) => p.node === selectedFile.node && p.path === selectedFile.path) : false
  const viewerMenu: EntryMenuItem[] = [
    { action: 'showInFolder', label: 'Show in folder', reason: null },
    {
      action: 'download',
      label: 'Download',
      reason: selectedOnline ? null : `${selectedFile?.node ?? 'This machine'} is offline. Downloads need it online.`,
    },
    { action: 'star', label: starredNow ? 'Remove from Starred' : 'Star', reason: null, testId: 'action-star' },
  ]
  const onViewerAction = (entry: FileEntry, action: EntryAction) => {
    if (!selectedFile) return
    if (action === 'showInFolder') navigate(browseHref(selectedFile.node, parentPath(entry.path)))
    else if (action === 'download') {
      triggerDownload(rawHref(selectedFile.node, entry.path, { download: true }), entry.name)
      recordRecent(selectedFile.node, entry.path, 'downloaded')
    } else if (action === 'star') void toggle(selectedFile.node, selectedFile.path, 'file')
  }
  const qlEntry = selectedItem
    ? (entries.entryOf(selectedItem) ?? (!selectedOnline || unknownKey === itemKey(selectedItem) ? fallbackEntry(selectedItem) : null))
    : null

  return (
    <div className="page" data-testid="starred-page">
      <div className="lib-head">
        <h1>
          <Star size={22} aria-hidden="true" />
          Starred
        </h1>
      </div>
      {body}
      {quickLook && selectedFile && (
        <QuickLook
          node={selectedFile.node}
          entry={qlEntry}
          disabled={!selectedOnline}
          canPrev={fileIndex > 0}
          canNext={fileIndex >= 0 && fileIndex < files.length - 1}
          onStep={step}
          onClose={closeQuickLook}
          guardRef={guardRef}
          menuItems={viewerMenu}
          onMenuAction={onViewerAction}
        />
      )}
    </div>
  )
}
