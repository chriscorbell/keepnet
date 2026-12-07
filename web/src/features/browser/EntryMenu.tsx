import {
  ArrowRightLeft,
  Check,
  CheckSquare,
  ClipboardPaste,
  Copy,
  Download,
  Eye,
  EyeOff,
  ExternalLink,
  FilePlus,
  FileUp,
  FolderOpen,
  FolderPlus,
  FolderSearch,
  FolderUp,
  Home,
  Info,
  LayoutGrid,
  List,
  Pencil,
  Sparkles,
  Star,
  Trash2,
  type LucideIcon,
} from 'lucide-react'
import { Fragment, useEffect, useLayoutEffect, useId, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react'
import { createPortal } from 'react-dom'
import { useMediaQuery, usePhone } from '../../ui/hooks'
import type { EntryAction, EntryMenuItem } from './entryMenu'
import { focusFiles } from './viewTypes'

const ICONS: Record<EntryAction, LucideIcon> = {
  open: FolderOpen,
  quickLook: Eye,
  showInFolder: FolderOpen,
  details: Info,
  star: Star,
  download: Download,
  select: CheckSquare,
  rename: Pencil,
  copyTo: Copy,
  moveTo: ArrowRightLeft,
  trash: Trash2,
  newFolder: FolderPlus,
  newFile: FilePlus,
  uploadFiles: FileUp,
  uploadFolder: FolderUp,
  paste: ClipboardPaste,
  setStartFolder: Home,
  resetStartFolder: Home,
  toggleHidden: Eye,
  defaultViewAuto: Sparkles,
  defaultViewList: List,
  defaultViewGrid: LayoutGrid,
  goToFolder: FolderSearch,
}

/** "Ctrl+Shift+." or "⌘⇧." as the `aria-keyshortcuts` value ("Control+Shift+Period"). */
function shortcutKeys(label: string): string {
  const keys = label.startsWith('⌘') ? ['Meta', 'Shift', label.slice(2)] : label.split('+').map((k) => (k === 'Ctrl' ? 'Control' : k))
  return keys.map((k) => (k === '.' ? 'Period' : k)).join('+')
}

/** A point in the window (client coordinates). */
export interface MenuPoint {
  x: number
  y: number
}

/** Touch screens get a bottom sheet; a mouse gets a small popover under the button. */
export function useSheetMenus(): boolean {
  const phone = usePhone()
  const coarse = useMediaQuery('(pointer: coarse)')
  return phone || coarse
}

interface Props {
  /** The entry's name, shown on the sheet and in the menu's accessible name. */
  name: string
  /** The menu's accessible name when "Actions for {name}" doesn't fit (the New menu, the view options). */
  label?: string
  /** The button that opened the menu: the popover sits under it. */
  anchor: HTMLElement | null
  /** Where a right-click (or the keyboard's menu key) opened it: the popover sits there, never as a sheet. */
  at?: MenuPoint | null
  items: readonly EntryMenuItem[]
  onSelect: (action: EntryAction) => void
  onClose: () => void
  /** Where the keyboard goes when the menu closes; the file list when this isn't given (the viewer gives itself). */
  restoreFocus?: () => void
}

/**
 * The actions menu of one file or folder, opened from its "Actions for …" button or a right-click
 * (which also opens it for a selection of several items or the folder itself). It is rendered
 * outside the (virtualized, scrolling) list so rows can come and go under it. On a phone it is a
 * bottom sheet with 44 px rows; with a mouse it is a popover next to the button or the pointer.
 */
export function EntryMenu({ name, label, anchor, at = null, items, onSelect, onClose, restoreFocus = focusFiles }: Props) {
  const sheet = useSheetMenus() && !at
  const id = useId()
  const list = useRef<HTMLDivElement>(null)
  const panel = useRef<HTMLDivElement>(null)
  const [style, setStyle] = useState<CSSProperties | undefined>(undefined)

  // Put the popover under the button (or at the pointer), or above when there is no room, and
  // inside the window.
  const atX = at?.x
  const atY = at?.y
  useLayoutEffect(() => {
    if (sheet || !panel.current || (!anchor && atX === undefined)) {
      setStyle(undefined)
      return
    }
    const { offsetWidth: w, offsetHeight: h } = panel.current
    const fit = (top: number, left: number) => ({
      top: Math.max(8, Math.min(window.innerHeight - h - 8, top)),
      left: Math.max(8, Math.min(window.innerWidth - w - 8, left)),
    })
    if (atX !== undefined && atY !== undefined) {
      setStyle(fit(atY + h > window.innerHeight - 8 ? atY - h : atY, atX))
      return
    }
    const rect = anchor!.getBoundingClientRect()
    const below = rect.bottom + 4
    const top = below + h > window.innerHeight - 8 ? Math.max(8, rect.top - h - 4) : below
    const left = Math.max(8, Math.min(window.innerWidth - w - 8, rect.right - w))
    setStyle({ top, left })
  }, [sheet, anchor, atX, atY, items.length])

  // Focus goes into the menu: the first usable item, or the panel itself so keys (Escape) still land here.
  useEffect(() => {
    const first = list.current?.querySelector<HTMLElement>('[role^="menuitem"]:not([aria-disabled="true"])')
    ;(first ?? panel.current)?.focus({ preventScroll: true })
  }, [])

  // When the menu goes away, focus goes to the list, not back to the "Actions" button: that button
  // would swallow Enter and Space (Space would open the menu again) and quick look would stop
  // answering the keyboard until an arrow key.
  const close = () => {
    onClose()
    restoreFocus()
  }

  const onKeyDown = (e: KeyboardEvent) => {
    const nodes = [...(list.current?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])]
    const at = nodes.indexOf(document.activeElement as HTMLElement)
    if (e.key === 'Escape') {
      e.stopPropagation()
      close()
    } else if (e.key === 'Tab') {
      e.preventDefault()
      close()
    } else if (nodes.length > 0 && (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End')) {
      e.preventDefault()
      const next =
        e.key === 'Home' ? 0 : e.key === 'End' ? nodes.length - 1 : e.key === 'ArrowDown' ? (at + 1) % nodes.length : (at - 1 + nodes.length) % nodes.length
      nodes[next]?.focus({ preventScroll: true })
    }
  }

  return createPortal(
    <div
      className={`entry-menu-backdrop${sheet ? ' is-sheet' : ''}`}
      onClick={(e) => e.target === e.currentTarget && close()}
      // A right-click outside closes the menu like a click; inside it, the browser's menu stays away.
      onContextMenu={(e) => {
        e.preventDefault()
        if (e.target === e.currentTarget) close()
      }}
    >
      <div ref={panel} className={`entry-menu${sheet ? ' is-sheet' : ''}`} style={style} tabIndex={-1} onKeyDown={onKeyDown}>
        {sheet && (
          <div className="entry-menu-head" id={id}>
            {name}
          </div>
        )}
        <div ref={list} role="menu" aria-label={label ?? `Actions for ${name}`}>
          {items.map((item) => {
            // A file's Open goes to a browser tab; a folder's Open goes into the folder.
            const Glyph =
              item.action === 'open' && items.some((i) => i.action === 'quickLook')
                ? ExternalLink
                : item.action === 'toggleHidden' && item.checked
                  ? EyeOff
                  : ICONS[item.action]
            const role = item.role === 'checkbox' ? 'menuitemcheckbox' : item.role === 'radio' ? 'menuitemradio' : 'menuitem'
            return (
              <Fragment key={item.action}>
                {item.separatorBefore && <div className="entry-menu-sep" role="separator" />}
                {item.heading && (
                  <div className="entry-menu-heading" role="presentation">
                    {item.heading}
                  </div>
                )}
                <button
                  type="button"
                  role={role}
                  className={`entry-menu-item${item.danger ? ' is-danger' : ''}${item.reason ? ' is-disabled' : ''}`}
                  aria-label={item.label}
                  aria-checked={item.role ? (item.checked ?? false) : undefined}
                  aria-disabled={item.reason ? true : undefined}
                  aria-description={item.reason ?? undefined}
                  aria-keyshortcuts={item.shortcut ? shortcutKeys(item.shortcut) : undefined}
                  data-testid={item.testId}
                  onClick={() => {
                    if (item.reason) return
                    close()
                    onSelect(item.action)
                  }}
                >
                  {item.role === 'radio' ? (
                    <span className="entry-menu-check" aria-hidden="true">
                      {item.checked && <Check size={16} />}
                    </span>
                  ) : (
                    <Glyph size={18} aria-hidden="true" />
                  )}
                  <span className="entry-menu-label">{item.label}</span>
                  {item.reason && <span className="entry-menu-reason">{item.reason}</span>}
                  {item.shortcut && !item.reason && <kbd className="entry-menu-shortcut">{item.shortcut}</kbd>}
                </button>
              </Fragment>
            )
          })}
        </div>
      </div>
    </div>,
    document.body,
  )
}
