import { ChevronDown, X } from 'lucide-react'
import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { CATEGORY_LABEL } from '../../app/format'
import { CategoryIcon } from '../browser/icons'
import {
  hasFilters,
  KIND_OPTIONS,
  MODIFIED_PRESETS,
  NO_FILTERS,
  SIZE_PRESETS,
  type Filters,
  type ModifiedPreset,
  type SizePreset,
} from './filters'

interface Chip {
  label: string
  active: boolean
  testId: string
  children: ReactNode
}

/** A filter button that opens a small panel under it. Escape and outside clicks close the panel only. */
function FilterChip({ label, active, testId, children }: Chip) {
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const trigger = useRef<HTMLButtonElement>(null)
  const panelId = useId()

  useEffect(() => {
    if (!open) return
    const onDown = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [open])

  return (
    <div
      className="filter-chip"
      ref={root}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && open) {
          e.stopPropagation()
          setOpen(false)
          trigger.current?.focus()
        }
      }}
      onBlur={(e) => {
        if (open && !e.currentTarget.contains(e.relatedTarget as Node | null)) setOpen(false)
      }}
    >
      <button
        ref={trigger}
        type="button"
        className={`chip${active ? ' is-active' : ''}`}
        aria-expanded={open}
        aria-controls={open ? panelId : undefined}
        data-testid={testId}
        onClick={() => setOpen((o) => !o)}
      >
        <span>{label}</span>
        <ChevronDown size={13} aria-hidden="true" />
      </button>
      {open && (
        <div id={panelId} className="chip-panel" role="group" aria-label={`${testId.replace('filter-', '')} filter`} tabIndex={-1}>
          {children}
        </div>
      )}
    </div>
  )
}

function toggle<T>(list: readonly T[], value: T): T[] {
  return list.includes(value) ? list.filter((v) => v !== value) : [...list, value]
}

function nodesLabel(nodes: readonly string[]): string {
  if (nodes.length === 0) return 'Nodes'
  return nodes.length === 1 ? (nodes[0] ?? 'Nodes') : `${nodes.length} nodes`
}

function kindsLabel(kinds: Filters['kinds']): string {
  if (kinds.length === 0) return 'Kind'
  return kinds.length === 1 ? CATEGORY_LABEL[kinds[0] ?? 'other'] : `${kinds.length} kinds`
}

function sizeLabel(f: Filters): string {
  if (f.size === 'any') return 'Size'
  if (f.size === 'custom') {
    const { minMb, maxMb } = f
    if (minMb && maxMb) return `${minMb}–${maxMb} MB`
    if (minMb) return `Over ${minMb} MB`
    if (maxMb) return `Under ${maxMb} MB`
    return 'Size'
  }
  return SIZE_PRESETS.find((p) => p.id === f.size)?.label ?? 'Size'
}

interface Props {
  filters: Filters
  onChange: (next: Filters) => void
  nodes: readonly { name: string; online: boolean }[]
}

export function FilterBar({ filters, onChange, nodes }: Props) {
  const radioGroup = useId()
  const set = (patch: Partial<Filters>) => onChange({ ...filters, ...patch })
  const customSize = filters.size === 'custom' && (filters.minMb !== '' || filters.maxMb !== '')

  return (
    <div className="search-filters" role="group" aria-label="Filters">
      <FilterChip label={nodesLabel(filters.nodes)} active={filters.nodes.length > 0} testId="filter-nodes">
        {nodes.length === 0 && <p className="chip-empty">No nodes yet.</p>}
        {nodes.map((n) => (
          <label key={n.name} className="chip-option">
            <input type="checkbox" checked={filters.nodes.includes(n.name)} onChange={() => set({ nodes: toggle(filters.nodes, n.name) })} />
            <span className="chip-option-label">{n.name}</span>
            {!n.online && <span className="chip-option-note">offline</span>}
          </label>
        ))}
      </FilterChip>

      <FilterChip label={kindsLabel(filters.kinds)} active={filters.kinds.length > 0} testId="filter-kind">
        {KIND_OPTIONS.map((kind) => (
          <label key={kind} className="chip-option">
            <input type="checkbox" checked={filters.kinds.includes(kind)} onChange={() => set({ kinds: toggle(filters.kinds, kind) })} />
            <CategoryIcon category={kind} size={15} />
            <span className="chip-option-label">{CATEGORY_LABEL[kind]}</span>
          </label>
        ))}
      </FilterChip>

      <FilterChip label={sizeLabel(filters)} active={filters.size !== 'any' && (filters.size !== 'custom' || customSize)} testId="filter-size">
        {SIZE_PRESETS.map((p) => (
          <label key={p.id} className="chip-option">
            <input type="radio" name={`${radioGroup}-size`} checked={filters.size === p.id} onChange={() => set({ size: p.id as SizePreset })} />
            <span className="chip-option-label">{p.label}</span>
          </label>
        ))}
        {filters.size === 'custom' && (
          <div className="chip-range">
            <label>
              <span>Min (MB)</span>
              <input
                type="number"
                min="0"
                inputMode="decimal"
                value={filters.minMb}
                onChange={(e) => set({ minMb: e.target.value })}
                data-testid="size-min"
              />
            </label>
            <label>
              <span>Max (MB)</span>
              <input
                type="number"
                min="0"
                inputMode="decimal"
                value={filters.maxMb}
                onChange={(e) => set({ maxMb: e.target.value })}
                data-testid="size-max"
              />
            </label>
          </div>
        )}
      </FilterChip>

      <FilterChip
        label={filters.modified === 'any' ? 'Modified' : (MODIFIED_PRESETS.find((p) => p.id === filters.modified)?.label ?? 'Modified')}
        active={filters.modified !== 'any'}
        testId="filter-modified"
      >
        {MODIFIED_PRESETS.map((p) => (
          <label key={p.id} className="chip-option">
            <input type="radio" name={`${radioGroup}-modified`} checked={filters.modified === p.id} onChange={() => set({ modified: p.id as ModifiedPreset })} />
            <span className="chip-option-label">{p.label}</span>
          </label>
        ))}
      </FilterChip>

      {hasFilters(filters) && (
        <button type="button" className="chip chip-clear" onClick={() => onChange(NO_FILTERS)} data-testid="filter-clear">
          <X size={13} aria-hidden="true" />
          <span>Clear filters</span>
        </button>
      )}
    </div>
  )
}
