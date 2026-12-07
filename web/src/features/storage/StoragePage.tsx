import { HardDrive } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import { usePrefs } from '../../app/prefs'
import { editWithin } from '../../app/unsaved'
import type { FileEntry, LargestFile, RecentItem } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useNow, useTapOpens } from '../../ui/hooks'
import { Spinner } from '../../ui/Spinner'
import { triggerDownload } from '../browser/download'
import { EntryMenu, type MenuPoint } from '../browser/EntryMenu'
import type { EntryAction, EntryMenuItem } from '../browser/entryMenu'
import { useFileOps } from '../fileops/useFileOps'
import { useNotices } from '../fileops/FileOpsProvider'
import { useRecentEntries } from '../home/recentEntries'
import { recordRecent } from '../library/api'
import { usePins } from '../library/pins'
import { useNodes } from '../nodes/nodes'
import { QuickLook } from '../preview/QuickLook'
import { useThumbExtensions } from '../preview/Thumb'
import { rowKey } from './largest'
import { LargestList, reasonOf } from './LargestList'
import { useLargest } from './useLargest'
import { useVanished } from './useVanished'
import { VolumesSection } from './VolumesSection'
import '../browser/browser.css'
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

const NO_ITEMS: readonly RecentItem[] = []

/** A listed file as a recent-list item, for the lookups that ask its machine about it. */
function itemOf(row: LargestFile): RecentItem {
  return { node: row.node, path: row.entry.path, name: row.entry.name, category: row.entry.category, at_ms: 0, action: 'opened' }
}

/** The open actions menu: a row's, from its "⋯" button (`anchor`) or a right-click (`at`). */
interface MenuState {
  row: LargestFile
  anchor: HTMLElement | null
  at: MenuPoint | null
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
  const { gone: vanished, markGone } = useVanished(largest.items, `${activeFilter ?? ''}|${hideHidden}|${largest.status}`)
  const rows = useMemo(() => largest.items.filter((r) => !vanished.has(rowKey(r))), [largest.items, vanished])

  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  const [quickLook, setQuickLook] = useState(false)
  const [menu, setMenu] = useState<MenuState | null>(null)
  /** A file whose machine didn't answer a stat: the viewer still shows it as the index has it. */
  const [unknownKey, setUnknownKey] = useState<string | null>(null)
  const guardRef = useRef<((action: () => void) => void) | null>(null)
  const guarded = useCallback((action: () => void) => (guardRef.current ? guardRef.current(action) : action()), [])
  /** Work waiting for the viewer to be gone (trashing the file it holds unsaved edits of). */
  const afterViewer = useRef<(() => void) | null>(null)

  const isOnlineNode = useCallback((name: string) => nodes.find((n) => n.name === name)?.online ?? false, [nodes])
  const isOnline = useCallback((row: LargestFile) => nodes.find((n) => n.name === row.node)?.online ?? row.online, [nodes])
  const entries = useRecentEntries(NO_ITEMS, isOnlineNode)
  const selectedIndex = selectedKey === null ? -1 : rows.findIndex((r) => rowKey(r) === selectedKey)
  const selected = rows[selectedIndex] ?? null
  const selectedOnline = selected ? isOnline(selected) : false
  // The viewer needs the machine's name even after its row went away (it closes itself then).
  const [viewerNode, setViewerNode] = useState('')
  // Where the keyboard goes when the viewer closes after its row vanished.
  const lastIndex = useRef(0)
  useEffect(() => {
    if (selectedIndex >= 0) lastIndex.current = selectedIndex
  }, [selectedIndex])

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
    // The arrow keys should land on the row again, or (when it is gone) on the one that took its place.
    window.requestAnimationFrame(() => {
      const list = document.querySelector('[data-testid="storage-largest"]')
      const at = list?.querySelectorAll('.st-row').length ?? 0
      const button =
        list?.querySelector<HTMLElement>('.st-row.is-selected .st-open') ??
        list?.querySelector<HTMLElement>(`.st-row[data-index="${Math.min(lastIndex.current, at - 1)}"] .st-open`)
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

  // The viewer needs the file as its machine has it now: ask when a file is opened or stepped to.
  const latest = useRef({ selected, entries, notices, markGone, closeQuickLook })
  useEffect(() => {
    latest.current = { selected, entries, notices, markGone, closeQuickLook }
  })
  useEffect(() => {
    const { selected: row, entries, notices, markGone, closeQuickLook } = latest.current
    if (!quickLook || !row || !selectedOnline) return
    const key = rowKey(row)
    let live = true
    void entries.resolve(itemOf(row)).then((found) => {
      if (!live) return
      if (found.status === 'gone') {
        notices.error(`${row.entry.name} is no longer on ${row.node}.`)
        markGone(key)
        closeQuickLook()
      } else if (found.status === 'unknown') setUnknownKey(key)
    })
    return () => {
      live = false
    }
  }, [quickLook, selectedKey, selectedOnline])

  const selectedKeyNow = useRef(selectedKey)
  useEffect(() => {
    selectedKeyNow.current = selectedKey
  })
  const { hasMore, loadingMore, moreError, loadMore } = largest
  const step = useCallback(
    (delta: -1 | 1) => {
      const next = rows[selectedIndex + delta]
      if (next) {
        setSelectedKey(rowKey(next))
        setViewerNode(next.node)
      } else if (delta === 1 && selectedKey !== null && hasMore) {
        // Past the last loaded row: load the next page, then step onto its first row (if the viewer is still where it was).
        const from = selectedKey
        void loadMore().then((added) => {
          if (added === null) notices.error("Couldn't load more files.")
          const first = added?.[0]
          if (first && selectedKeyNow.current === from) {
            setSelectedKey(rowKey(first))
            setViewerNode(first.node)
          }
        })
      }
    },
    [rows, selectedIndex, selectedKey, hasMore, loadMore, notices],
  )
  // Near the end of what is loaded, the viewer asks for the next page ahead of the arrow.
  useEffect(() => {
    if (quickLook && hasMore && !loadingMore && moreError === null && selectedIndex >= 0 && selectedIndex >= rows.length - 3) void loadMore()
  }, [quickLook, hasMore, loadingMore, moreError, loadMore, selectedIndex, rows.length])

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
      void pins.toggle(row.node, row.entry.path, 'file')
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

  const openMenu = useCallback((row: LargestFile, anchor: HTMLElement | null, at: MenuPoint | null) => setMenu({ row, anchor, at }), [])
  // The menu of a row that went away (trashed, moved) goes with it.
  if (menu && !rows.some((r) => rowKey(r) === rowKey(menu.row))) setMenu(null)

  const menuItems = (row: LargestFile): EntryMenuItem[] => {
    const reason = offlineReason(row) ? 'Machine is offline' : null
    const starred = pins.findPin(row.node, row.entry.path) !== undefined
    return [
      { action: 'quickLook', label: 'Quick look', reason: null, testId: 'storage-action-quicklook' },
      { action: 'showInFolder', label: 'Show in folder', reason: null, testId: 'storage-action-folder' },
      { action: 'star', label: starred ? 'Remove from Starred' : 'Star', reason: null, testId: 'storage-action-star' },
      { action: 'download', label: 'Download', reason, testId: 'storage-action-download' },
      { action: 'trash', label: 'Move to trash', reason, danger: true, testId: 'storage-action-trash' },
    ]
  }
  const onMenuAction = (row: LargestFile, action: EntryAction) => {
    if (action === 'quickLook') open(row)
    else if (action === 'showInFolder') showInFolder(row)
    else if (action === 'star') toggleStar(row)
    else if (action === 'download') download(row)
    else if (action === 'trash') trash(row)
  }
  /** The keyboard goes back to the row whose menu closed. */
  const focusMenuRow = (row: LargestFile) => {
    const el = [...document.querySelectorAll<HTMLElement>('.st-row')].find((r) => r.dataset.node === row.node && r.dataset.path === row.entry.path)
    el?.querySelector<HTMLElement>('.st-open')?.focus({ preventScroll: true })
  }

  // The viewer's "⋯" menu: what the rows' own menu offers (Quick look being what is on screen).
  const viewerReason = selectedOnline ? null : `${selected?.node ?? 'This machine'} is offline.`
  const viewerStarred = selected ? pins.findPin(selected.node, selected.entry.path) !== undefined : false
  const viewerMenu: EntryMenuItem[] = [
    { action: 'showInFolder', label: 'Show in folder', reason: null },
    { action: 'star', label: viewerStarred ? 'Remove from Starred' : 'Star', reason: null, testId: 'action-star' },
    { action: 'download', label: 'Download', reason: viewerReason },
    { action: 'trash', label: 'Move to trash', reason: viewerReason, danger: true },
  ]
  const onViewerAction = (entry: FileEntry, action: EntryAction) => {
    if (!selected || entry.path !== selected.entry.path) return
    if (action === 'showInFolder') navigate(browseHref(selected.node, parentPath(entry.path)))
    else if (action === 'star') toggleStar(selected)
    else if (action === 'download') download(selected)
    else if (action === 'trash') trash(selected)
  }
  // What the viewer shows: the file as its machine has it now (none until it answers), or as the
  // index has it when the machine is offline or doesn't answer.
  const qlEntry = selected
    ? selectedOnline
      ? (entries.entryOf(itemOf(selected)) ?? (unknownKey === rowKey(selected) ? selected.entry : null))
      : selected.entry
    : null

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
                menuKey={menu ? rowKey(menu.row) : null}
                onMenu={openMenu}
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
                  <LoadMore onLoad={() => void largest.loadMore()} loading={largest.loadingMore} failed={largest.moreError !== null} />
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
          entry={qlEntry}
          disabled={!selectedOnline}
          canPrev={selectedIndex > 0}
          canNext={selectedIndex >= 0 && (selectedIndex < rows.length - 1 || largest.hasMore)}
          onStep={step}
          onClose={closeQuickLook}
          guardRef={guardRef}
          menuItems={viewerMenu}
          onMenuAction={onViewerAction}
          // The file left the list (trashed, moved away); a null entry while the machine is still being asked is not that.
          onGone={() => !selected && closeQuickLook()}
        />
      )}
      {menu && (
        <EntryMenu
          name={menu.row.entry.name}
          anchor={menu.anchor}
          at={menu.at}
          items={menuItems(menu.row)}
          onSelect={(action) => onMenuAction(menu.row, action)}
          onClose={() => setMenu(null)}
          restoreFocus={() => focusMenuRow(menu.row)}
        />
      )}
    </div>
  )
}
