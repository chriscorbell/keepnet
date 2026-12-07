import { Download, Eye, FolderOpen, HardDrive, Star, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import { usePrefs } from '../../app/prefs'
import { editWithin } from '../../app/unsaved'
import type { FileEntry, LargestFile } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useNow, useTapOpens } from '../../ui/hooks'
import { Spinner } from '../../ui/Spinner'
import { triggerDownload } from '../browser/download'
import type { EntryAction, EntryMenuItem } from '../browser/entryMenu'
import { useFileOps } from '../fileops/useFileOps'
import { useNotices } from '../fileops/FileOpsProvider'
import { recordRecent } from '../library/api'
import { usePins } from '../library/pins'
import { useNodes } from '../nodes/nodes'
import { QuickLook } from '../preview/QuickLook'
import { useThumbExtensions } from '../preview/Thumb'
import { rowKey } from './largest'
import { LargestList, reasonOf } from './LargestList'
import type { RowMenuItem } from './RowMenu'
import { useLargest } from './useLargest'
import { useVanished } from './useVanished'
import { VolumesSection } from './VolumesSection'
import './storage.css'

/** The "Load more" button; it also loads the next page by itself when scrolled into view (where the browser can tell). */
function LoadMore({ onLoad, loading, failed }: { onLoad: () => void; loading: boolean; failed: boolean }) {
  const button = useRef<HTMLButtonElement>(null)
  const latest = useRef(onLoad)
  useEffect(() => {
    latest.current = onLoad
  })
  useEffect(() => {
    const el = button.current
    if (!el || loading || failed || typeof IntersectionObserver === 'undefined') return
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) latest.current()
      },
      { rootMargin: '300px' },
    )
    io.observe(el)
    return () => io.disconnect()
  }, [loading, failed])
  return (
    <button ref={button} type="button" className="btn btn-default btn-md" onClick={onLoad} disabled={loading} data-testid="storage-load-more">
      {loading ? 'Loading…' : 'Load more'}
    </button>
  )
}

/** The Storage page: how full every machine's disks are, and the biggest files on all of them. */
export default function StoragePage() {
  useDocumentTitle('Storage — Keepnet')
  const { nodes, status: nodesStatus } = useNodes()
  const prefs = usePrefs()
  const now = useNow()
  const notices = useNotices()
  const fileOps = useFileOps()
  const pins = usePins()
  const thumbs = useThumbExtensions()
  const tapOpens = useTapOpens()

  const [filter, setFilter] = useState<string>('')
  // A machine that went away (removed) while chosen: back to all machines.
  const activeFilter = filter !== '' && nodes.some((n) => n.name === filter) ? filter : null
  const hideHidden = !prefs.show_hidden
  const largest = useLargest(activeFilter, hideHidden)
  const vanished = useVanished(largest.items, `${activeFilter ?? ''}|${hideHidden}|${largest.status}`)
  const rows = useMemo(() => largest.items.filter((r) => !vanished.has(rowKey(r))), [largest.items, vanished])

  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  const [quickLook, setQuickLook] = useState(false)
  const guardRef = useRef<((action: () => void) => void) | null>(null)
  const guarded = useCallback((action: () => void) => (guardRef.current ? guardRef.current(action) : action()), [])
  /** Work waiting for the viewer to be gone (trashing the file it holds unsaved edits of). */
  const afterViewer = useRef<(() => void) | null>(null)

  const isOnline = useCallback((row: LargestFile) => nodes.find((n) => n.name === row.node)?.online ?? row.online, [nodes])
  const selectedIndex = selectedKey === null ? -1 : rows.findIndex((r) => rowKey(r) === selectedKey)
  const selected = rows[selectedIndex] ?? null
  const selectedOnline = selected ? isOnline(selected) : false
  // The viewer needs the machine's name even after its row went away (it closes itself then).
  const [viewerNode, setViewerNode] = useState('')

  const select = useCallback(
    (row: LargestFile) => {
      if (rowKey(row) === selectedKey) return
      guarded(() => setSelectedKey(rowKey(row)))
    },
    [guarded, selectedKey],
  )
  const open = useCallback(
    (row: LargestFile) => {
      guarded(() => {
        setSelectedKey(rowKey(row))
        setViewerNode(row.node)
        setQuickLook(true)
      })
    },
    [guarded],
  )
  const closeQuickLook = useCallback(() => {
    setQuickLook(false)
    // The arrow keys should land on the row again.
    window.requestAnimationFrame(() => {
      const button = document.querySelector<HTMLElement>('.st-row.is-selected .st-open')
      button?.scrollIntoView?.({ block: 'nearest' })
      button?.focus({ preventScroll: true })
    })
  }, [])
  // Work that waited for the viewer to go away starts once it is gone.
  useEffect(() => {
    if (quickLook) return
    const run = afterViewer.current
    afterViewer.current = null
    run?.()
  }, [quickLook])
  // Stepping through files in the viewer keeps the selected row in view beside it.
  useEffect(() => {
    if (quickLook && selectedKey) document.querySelector('.st-row.is-selected')?.scrollIntoView?.({ block: 'nearest' })
  }, [quickLook, selectedKey])

  const step = useCallback(
    (delta: -1 | 1) => {
      const next = rows[selectedIndex + delta]
      if (!next) return
      setSelectedKey(rowKey(next))
      setViewerNode(next.node)
    },
    [rows, selectedIndex],
  )

  const offlineReason = useCallback(
    (row: LargestFile) => reasonOf(row, nodes.find((n) => n.name === row.node)),
    [nodes],
  )

  const download = useCallback(
    (row: LargestFile) => {
      triggerDownload(rawHref(row.node, row.entry.path, { download: true }), row.entry.name)
      recordRecent(row.node, row.entry.path, 'downloaded')
    },
    [],
  )
  const showInFolder = useCallback((row: LargestFile) => navigate(browseHref(row.node, parentPath(row.entry.path))), [])
  const toggleStar = useCallback(
    (row: LargestFile) => {
      const found = pins.findPin(row.node, row.entry.path)
      if (found) void pins.unpin(found.id)
      else void pins.pin(row.node, row.entry.path, 'file')
    },
    [pins],
  )
  const trash = useCallback(
    (row: LargestFile) => {
      const reason = offlineReason(row)
      if (reason) {
        notices.error(`${reason}. Moving to the trash needs it online.`)
        return
      }
      const go = () => void fileOps.trash(row.node, [row.entry])
      // The file the viewer holds unsaved edits of: ask once, then close the viewer before the trash runs.
      if (quickLook && editWithin(row.node, [row.entry])) {
        guarded(() => {
          afterViewer.current = go
          setQuickLook(false)
        })
      } else go()
    },
    [fileOps, guarded, notices, offlineReason, quickLook],
  )

  const menuItems = useCallback(
    (row: LargestFile): RowMenuItem[] => {
      const reason = offlineReason(row)
      const starred = pins.findPin(row.node, row.entry.path) !== undefined
      return [
        { key: 'quickLook', label: 'Quick look', icon: <Eye size={18} aria-hidden="true" />, onSelect: () => open(row), testId: 'storage-action-quicklook' },
        { key: 'showInFolder', label: 'Show in folder', icon: <FolderOpen size={18} aria-hidden="true" />, onSelect: () => showInFolder(row), testId: 'storage-action-folder' },
        {
          key: 'star',
          label: starred ? 'Remove from starred' : 'Add to starred',
          icon: <Star size={18} aria-hidden="true" fill={starred ? 'currentColor' : 'none'} />,
          onSelect: () => toggleStar(row),
          testId: 'storage-action-star',
        },
        {
          key: 'download',
          label: 'Download',
          icon: <Download size={18} aria-hidden="true" />,
          reason: reason ? 'Machine is offline' : null,
          onSelect: () => download(row),
          testId: 'storage-action-download',
        },
        {
          key: 'trash',
          label: 'Move to trash',
          icon: <Trash2 size={18} aria-hidden="true" />,
          reason: reason ? 'Machine is offline' : null,
          danger: true,
          onSelect: () => trash(row),
          testId: 'storage-action-trash',
        },
      ]
    },
    [download, offlineReason, open, pins, showInFolder, toggleStar, trash],
  )

  // The viewer's "⋯" menu: what the rows' own menu offers (Quick look being what is on screen).
  const viewerReason = selectedOnline ? null : `${selected?.node ?? 'This machine'} is offline.`
  const viewerMenu: EntryMenuItem[] = [
    { action: 'showInFolder', label: 'Show in folder', reason: null },
    { action: 'download', label: 'Download', reason: viewerReason },
    { action: 'trash', label: 'Move to trash', reason: viewerReason, danger: true },
  ]
  const onViewerAction = (entry: FileEntry, action: EntryAction) => {
    if (!selected || entry.path !== selected.entry.path) return
    if (action === 'showInFolder') navigate(browseHref(selected.node, parentPath(entry.path)))
    else if (action === 'download') download(selected)
    else if (action === 'trash') trash(selected)
  }

  let body
  if (nodesStatus === 'loading' && nodes.length === 0) {
    body = (
      <div className="pane-center">
        <Spinner label="Loading machines" />
      </div>
    )
  } else {
    body = (
      <>
        {nodes.length > 0 && <VolumesSection nodes={nodes} now={now} />}

        <section className="st-section" aria-labelledby="st-largest-h" data-testid="storage-largest-section">
          <div className="st-section-head">
            <h2 id="st-largest-h">Largest files</h2>
            <div className="st-filter">
              <label htmlFor="st-node-filter" className="st-filter-label">
                Machine
              </label>
              <select id="st-node-filter" data-testid="storage-node-filter" value={activeFilter ?? ''} onChange={(e) => setFilter(e.target.value)}>
                <option value="">All machines</option>
                {nodes.map((n) => (
                  <option key={n.id} value={n.name}>
                    {n.name}
                    {n.online ? '' : ' (offline)'}
                  </option>
                ))}
              </select>
            </div>
          </div>

          {largest.status === 'loading' ? (
            <div className="pane-center">
              <Spinner label="Loading the largest files" />
            </div>
          ) : largest.status === 'error' ? (
            <EmptyState icon={HardDrive} title="Can't load the largest files" tone="error" testId="storage-error">
              <p>{largest.error}</p>
              <Button onClick={largest.reload} data-testid="storage-retry">
                Try again
              </Button>
            </EmptyState>
          ) : rows.length === 0 && !largest.hasMore ? (
            <EmptyState icon={HardDrive} title={activeFilter ? `Nothing indexed on ${activeFilter}` : 'No files indexed yet'} testId="storage-empty">
              <p>
                {hideHidden ? 'Hidden files are left out. ' : ''}
                Once a machine has scanned its folders, its biggest files show up here.
              </p>
            </EmptyState>
          ) : (
            <>
              <div className="st-table">
              <div className="st-head" aria-hidden="true">
                <span className="st-h-name">Name</span>
                <span className="st-h-machine">Machine</span>
                <span className="st-h-folder">Folder</span>
                <span className="st-h-size">Size ↓</span>
                <span className="st-h-when">Modified</span>
                <span className="st-h-menu" />
              </div>
              <LargestList
                rows={rows}
                nodes={nodes}
                selectedKey={selected ? rowKey(selected) : null}
                now={now}
                thumbs={thumbs}
                tapOpens={tapOpens}
                isStarred={(r) => pins.findPin(r.node, r.entry.path) !== undefined}
                menuItems={menuItems}
                onSelect={select}
                onOpen={open}
                onToggleStar={toggleStar}
                onTrash={trash}
              />
              </div>
              {(largest.hasMore || largest.moreError) && (
                <div className="st-more">
                  {largest.moreError && (
                    <p className="st-more-error" role="alert">
                      Couldn't load more. {largest.moreError}
                    </p>
                  )}
                  <LoadMore onLoad={largest.loadMore} loading={largest.loadingMore} failed={largest.moreError !== null} />
                </div>
              )}
            </>
          )}
        </section>
      </>
    )
  }

  return (
    <div className="page st-page" data-testid="storage-page">
      <h1>
        <HardDrive size={22} aria-hidden="true" />
        Storage
      </h1>
      <div
        className="st-body"
        onClick={(e) => {
          // A click on the empty page clears the selection (when the viewer isn't showing it).
          if (!quickLook && !(e.target as Element).closest('.st-row, a, button, select, label')) setSelectedKey(null)
        }}
      >
        {body}
      </div>
      {quickLook && viewerNode !== '' && (
        <QuickLook
          node={selected?.node ?? viewerNode}
          entry={selected?.entry ?? null}
          disabled={!selectedOnline}
          canPrev={selectedIndex > 0}
          canNext={selectedIndex >= 0 && selectedIndex < rows.length - 1}
          onStep={step}
          onClose={closeQuickLook}
          guardRef={guardRef}
          menuItems={viewerMenu}
          onMenuAction={onViewerAction}
          onGone={() => setQuickLook(false)}
        />
      )}
    </div>
  )
}
