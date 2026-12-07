import { MoreVertical } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { useSheetMenus } from '../browser/EntryMenu'
import '../browser/browser.css'

export interface RowMenuItem {
  key: string
  label: string
  icon: ReactNode
  onSelect: () => void
  /** Why the item can't be used right now; shown beside the label. */
  reason?: string | null
  danger?: boolean
  testId?: string
}

interface Props {
  /** The file's name: the sheet's heading and the menu's accessible name. */
  name: string
  items: readonly RowMenuItem[]
  /** Called as the menu closes, to put the keyboard back on the row. */
  restoreFocus: () => void
}

/**
 * A file row's "⋯" menu: a popover under the button with a mouse, a bottom sheet on a phone or a
 * touch screen. It looks like the folder view's actions menu (same styles) but takes its own
 * items, so Star and Unstar can sit beside Quick look and Download.
 */
export function RowMenu({ name, items, restoreFocus }: Props) {
  const [open, setOpen] = useState(false)
  const trigger = useRef<HTMLButtonElement>(null)
  const panel = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const [style, setStyle] = useState<CSSProperties | undefined>(undefined)
  const sheet = useSheetMenus()
  const id = useId()

  const close = () => {
    setOpen(false)
    restoreFocus()
  }

  useLayoutEffect(() => {
    if (!open || sheet || !panel.current || !trigger.current) {
      setStyle(undefined)
      return
    }
    const { offsetWidth: w, offsetHeight: h } = panel.current
    const rect = trigger.current.getBoundingClientRect()
    const below = rect.bottom + 4
    const top = below + h > window.innerHeight - 8 ? Math.max(8, rect.top - h - 4) : below
    const left = Math.max(8, Math.min(window.innerWidth - w - 8, rect.right - w))
    setStyle({ top, left })
  }, [open, sheet, items.length])

  useEffect(() => {
    if (!open) return
    const first = list.current?.querySelector<HTMLElement>('[role="menuitem"]:not([aria-disabled="true"])')
    ;(first ?? panel.current)?.focus({ preventScroll: true })
  }, [open])

  const onKeyDown = (e: KeyboardEvent) => {
    const nodes = [...(list.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])]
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

  return (
    <>
      <button
        ref={trigger}
        type="button"
        className="menu-trigger st-menu-trigger"
        aria-label={`Actions for ${name}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        data-testid="storage-row-menu"
        onClick={() => setOpen((o) => !o)}
      >
        <MoreVertical size={18} aria-hidden="true" />
      </button>
      {open &&
        createPortal(
          <div
            className={`entry-menu-backdrop${sheet ? ' is-sheet' : ''}`}
            onClick={(e) => e.target === e.currentTarget && close()}
            onContextMenu={(e) => {
              e.preventDefault()
              if (e.target === e.currentTarget) close()
            }}
          >
            <div ref={panel} className={`entry-menu${sheet ? ' is-sheet' : ''}`} style={style} tabIndex={-1} onKeyDown={onKeyDown}>
              {sheet && <div className="entry-menu-head">{name}</div>}
              <div ref={list} id={id} role="menu" aria-label={`Actions for ${name}`}>
                {items.map((item) => (
                  <button
                    key={item.key}
                    type="button"
                    role="menuitem"
                    className={`entry-menu-item${item.danger ? ' is-danger' : ''}${item.reason ? ' is-disabled' : ''}`}
                    aria-label={item.label}
                    aria-disabled={item.reason ? true : undefined}
                    aria-description={item.reason ?? undefined}
                    data-testid={item.testId}
                    onClick={() => {
                      if (item.reason) return
                      close()
                      item.onSelect()
                    }}
                  >
                    {item.icon}
                    <span className="entry-menu-label">{item.label}</span>
                    {item.reason && <span className="entry-menu-reason">{item.reason}</span>}
                  </button>
                ))}
              </div>
            </div>
          </div>,
          document.body,
        )}
    </>
  )
}
