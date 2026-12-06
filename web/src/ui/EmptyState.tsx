import type { LucideIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import './ui.css'

interface Props {
  icon?: LucideIcon
  title: string
  children?: ReactNode
  tone?: 'default' | 'error'
  testId?: string
}

export function EmptyState({ icon: Icon, title, children, tone = 'default', testId }: Props) {
  return (
    <div className={`empty-state${tone === 'error' ? ' is-error' : ''}`} data-testid={testId}>
      {Icon && <Icon size={36} strokeWidth={1.5} aria-hidden="true" />}
      <h2>{title}</h2>
      {children && <div className="empty-body">{children}</div>}
    </div>
  )
}
