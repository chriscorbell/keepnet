import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import './ui.css'

export interface MenuItem {
  label: string
  icon?: ReactNode
  onSelect: () => void
  danger?: boolean
}

interface Props {
  label: string
  trigger: ReactNode
  items: MenuItem[]
  align?: 'start' | 'end'
  placement?: 'above' | 'below'
  className?: string
}

/** A small popup menu: click-outside and Escape close it, arrow keys move between items. */
export function Menu({ label, trigger, items, align = 'start', placement = 'below', className }: Props) {
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const id = useId()

  useEffect(() => {
    if (!open) return
    const onDown = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    root.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus()
    return () => document.removeEventListener('mousedown', onDown)
  }, [open])

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      setOpen(false)
      root.current?.querySelector<HTMLElement>('[aria-haspopup]')?.focus()
      e.stopPropagation()
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const nodes = [...(root.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])]
      if (nodes.length === 0) return
      e.preventDefault()
      const i = nodes.indexOf(document.activeElement as HTMLElement)
      const next = e.key === 'ArrowDown' ? (i + 1) % nodes.length : (i - 1 + nodes.length) % nodes.length
      nodes[next]?.focus()
    }
  }

  return (
    <div className={`menu${className ? ` ${className}` : ''}`} ref={root} onKeyDown={onKeyDown}>
      <button
        type="button"
        className="menu-trigger"
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen((o) => !o)}
      >
        {trigger}
      </button>
      {open && (
        <div id={id} role="menu" aria-label={label} className={`menu-list align-${align} place-${placement}`}>
          {items.map((item) => (
            <button
              key={item.label}
              type="button"
              role="menuitem"
              className={`menu-item${item.danger ? ' is-danger' : ''}`}
              onClick={() => {
                setOpen(false)
                item.onSelect()
              }}
            >
              {item.icon}
              {item.label}
            </button>
          ))}
        </div>
      )}
    </div>
  )
}
