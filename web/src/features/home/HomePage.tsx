import { Clock, Compass, Plus } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import type { FileEntry, Pin, RecentItem } from '../../proto/generated'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useNow, useTapOpens } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import { triggerDownload } from '../browser/download'
import type { EntryAction, EntryMenuItem } from '../browser/entryMenu'
import { useNotices } from '../fileops/FileOpsProvider'
import { recordRecent } from '../library/api'
import { usePins } from '../library/pins'
import { starredItem } from '../library/starredItem'
import { useRecent } from '../library/recent'
import { useNodes } from '../nodes/nodes'
import { QuickLook } from '../preview/QuickLook'
import { useThumbExtensions } from '../preview/Thumb'
import { MachineCards, StarredChips } from './Machines'
import { fallbackEntry, itemKey, useRecentEntries } from './recentEntries'
import { RecentFiles } from './RecentFiles'
import './home.css'

/** How many recent files the page shows; the Recent page has the rest. */
export const HOME_RECENT = 24

/** The value as it was when `frozen` last turned on, until it turns off. Keeps the order of a list steady while quick look steps through it. */
function useFrozen<T>(value: T, frozen: boolean): T {
  const [snapshot, setSnapshot] = useState<T | null>(null)
  if (frozen && snapshot === null) setSnapshot(value)
  else if (!frozen && snapshot !== null) setSnapshot(null)
  return frozen && snapshot !== null ? snapshot : value
}

/** `/`: the machines, the starred folders and files and the recent files from all of them. */
export function HomePage() {
  useDocumentTitle('Keepnet')
  const { nodes, status } = useNodes()
  const now = useNow()
  const notices = useNotices()
  const { pins, toggle } = usePins()
  const recent = useRecent(HOME_RECENT)
  const thumbs = useThumbExtensions()
  const tapOpens = useTapOpens()

  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  /** Which list the viewer steps through: the recent files, or the starred files. */
  const [source, setSource] = useState<'recent' | 'starred'>('recent')
  const [quickLook, setQuickLook] = useState(false)
  /** A recent file whose machine didn't answer a stat: quick look still tries it, with what the list knows. */
  const [unknownKey, setUnknownKey] = useState<string | null>(null)
  const guardRef = useRef<((action: () => void) => void) | null>(null)
  const guarded = useCallback((action: () => void) => (guardRef.current ? guardRef.current(action) : action()), [])

  const isOnline = useCallback((node: string) => nodes.find((n) => n.name === node)?.online ?? false, [nodes])
  const starredFiles = useMemo(() => pins.filter((p) => p.kind === 'file').map(starredItem), [pins])
  const recentItems = useFrozen<readonly RecentItem[]>(recent.items, quickLook && source === 'recent')
  const starredItems = useFrozen<readonly RecentItem[]>(starredFiles, quickLook && source === 'starred')
  const items = source === 'starred' ? starredItems : recentItems
  const entries = useRecentEntries(useMemo(() => [...recentItems, ...starredItems], [recentItems, starredItems]), isOnline)
  const selected = items.find((i) => itemKey(i) === selectedKey) ?? null
  const selectedIndex = selected ? items.indexOf(selected) : -1

  const select = useCallback(
    (item: RecentItem) => {
      if (itemKey(item) === selectedKey && source === 'recent') return
      guarded(() => {
        setSource('recent')
        setSelectedKey(itemKey(item))
      })
    },
    [guarded, selectedKey, source],
  )
  const open = useCallback(
    (item: RecentItem, from: 'recent' | 'starred' = 'recent') => {
      if (entries.isGone(item)) {
        notices.error(`${item.name} is no longer on ${item.node}.`)
        return
      }
      guarded(() => {
        setSource(from)
        setSelectedKey(itemKey(item))
        setQuickLook(true)
      })
    },
    [entries, guarded, notices],
  )
  const openStarred = useCallback((pin: Pin) => open(starredItem(pin), 'starred'), [open])
  const closeQuickLook = useCallback(() => {
    setQuickLook(false)
    // The arrow keys should land on the card again.
    window.requestAnimationFrame(() => {
      const card = document.querySelector<HTMLElement>('.rc.is-selected .rc-open, .chip.is-selected')
      card?.scrollIntoView?.({ block: 'nearest' })
      card?.focus({ preventScroll: true })
    })
  }, [])
  // Stepping through files in quick look keeps the selected card in view beside it.
  useEffect(() => {
    if (quickLook && selectedKey) document.querySelector('.rc.is-selected, .chip.is-selected')?.scrollIntoView?.({ block: 'nearest' })
  }, [quickLook, selectedKey])

  // Quick look needs the file as the machine has it now: ask when it isn't known yet, once per
  // opening (a machine that can't answer isn't asked again until the file is chosen again).
  const selectedOnline = selected ? isOnline(selected.node) : false
  const isKnown = selected ? entries.entryOf(selected) !== null : false
  const latest = useRef({ selected, entries, notices })
  useEffect(() => {
    latest.current = { selected, entries, notices }
  })
  useEffect(() => {
    const { selected, entries, notices } = latest.current
    if (!quickLook || !selected || !selectedOnline || isKnown) return
    const key = itemKey(selected)
    let live = true
    void entries.resolve(selected).then((found) => {
      if (!live) return
      if (found.status === 'gone') {
        notices.error(`${selected.name} is no longer on ${selected.node}.`)
        setQuickLook(false)
      } else if (found.status === 'unknown') {
        setUnknownKey(key)
      }
    })
    return () => {
      live = false
    }
  }, [quickLook, selectedKey, selectedOnline, isKnown])

  // A file that went away under an open quick look (the list refetched without it): quick look closes.
  if (quickLook && !selected) setQuickLook(false)

  const step = useCallback(
    (delta: -1 | 1) => {
      const next = items[selectedIndex + delta]
      if (next) setSelectedKey(itemKey(next))
    },
    [items, selectedIndex],
  )

  let body
  if (status === 'loading') {
    body = (
      <div className="pane-center">
        <Spinner label="Loading machines" />
      </div>
    )
  } else if (nodes.length === 0) {
    body = (
      <EmptyState icon={Compass} title="No nodes yet" testId="home-empty">
        <p>Install the agent on a machine and join it to this hub to see its files here.</p>
        <Link href="/admin" className="btn btn-primary btn-md">
          <Plus size={16} aria-hidden="true" />
          Add a node
        </Link>
      </EmptyState>
    )
  } else {
    body = (
      <>
        <section className="home-section" aria-labelledby="home-machines-h" data-testid="home-machines">
          <h2 id="home-machines-h">Machines</h2>
          <MachineCards nodes={nodes} now={now} />
        </section>

        {pins.length > 0 && (
          <section className="home-section" aria-labelledby="home-starred-h">
            <div className="home-section-head">
              <h2 id="home-starred-h">Starred</h2>
              <Link href="/starred" className="home-more">
                Show all
              </Link>
            </div>
            <StarredChips pins={pins} nodes={nodes} selectedKey={source === 'starred' ? selectedKey : null} onOpenFile={openStarred} />
          </section>
        )}

        <section className="home-section" aria-labelledby="home-recent-h" data-testid="home-recent">
          <div className="home-section-head">
            <h2 id="home-recent-h">Recent files</h2>
            <Link href="/recent" className="home-more">
              Show all
            </Link>
          </div>
          {recentItems.length > 0 ? (
            <RecentFiles
              items={recentItems}
              nodes={nodes}
              entries={entries}
              selectedKey={source === 'recent' && selected ? itemKey(selected) : null}
              now={now}
              thumbs={thumbs}
              tapOpens={tapOpens}
              onSelect={select}
              onOpen={open}
              onEscape={() => quickLook && guarded(closeQuickLook)}
            />
          ) : recent.status === 'loading' ? (
            <div className="pane-center">
              <Spinner label="Loading recent files" />
            </div>
          ) : recent.status === 'error' ? (
            <p className="home-note is-error" data-testid="home-recent-error">
              Can't load recent files. {recent.error ?? ''}
            </p>
          ) : (
            <div className="home-note" data-testid="home-recent-empty">
              <Clock size={18} aria-hidden="true" />
              <span>Files you preview or download show up here, from every machine.</span>
            </div>
          )}
        </section>
      </>
    )
  }

  // The viewer's "⋯" menu: what the cards' own menu offers (Quick look being what is on screen).
  const selectedStarred = selected ? pins.some((p) => p.node === selected.node && p.path === selected.path) : false
  const viewerMenu: EntryMenuItem[] = [
    { action: 'showInFolder', label: 'Show in folder', reason: null },
    { action: 'star', label: selectedStarred ? 'Remove from Starred' : 'Star', reason: null, testId: 'action-star' },
    { action: 'download', label: 'Download', reason: selectedOnline ? null : `${selected?.node ?? 'This machine'} is offline. Downloads need it online.` },
  ]
  const onViewerAction = (entry: FileEntry, action: EntryAction) => {
    if (!selected) return
    if (action === 'showInFolder') {
      // navigate() asks about unsaved edits itself, and Home unmounts (the viewer with it) on arrival.
      navigate(browseHref(selected.node, parentPath(entry.path)))
    } else if (action === 'star') {
      void toggle(selected.node, selected.path, 'file')
    } else if (action === 'download') {
      triggerDownload(rawHref(selected.node, entry.path, { download: true }), entry.name)
      recordRecent(selected.node, entry.path, 'downloaded')
    }
  }

  const qlEntry = selected
    ? (entries.entryOf(selected) ?? (!selectedOnline || unknownKey === itemKey(selected) ? fallbackEntry(selected) : null))
    : null

  return (
    <div className="home" data-testid="home-page">
      <div
        className="home-scroll"
        onClick={(e) => {
          // A click on the empty page clears the selection (when quick look isn't showing it).
          if (!quickLook && !(e.target as Element).closest('.rc, a, button')) setSelectedKey(null)
        }}
      >
        <div className="home-inner">
          <h1 className="visually-hidden">Home</h1>
          {body}
        </div>
      </div>
      {quickLook && selected && (
        <QuickLook
          node={selected.node}
          entry={qlEntry}
          disabled={!selectedOnline}
          canPrev={selectedIndex > 0}
          canNext={selectedIndex >= 0 && selectedIndex < items.length - 1}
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
