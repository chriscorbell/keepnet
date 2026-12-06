import type { ButtonHTMLAttributes } from 'react'
import './ui.css'

type Props = ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: 'default' | 'primary' | 'danger' | 'ghost'
  size?: 'md' | 'sm'
}

export function Button({ variant = 'default', size = 'md', className, type = 'button', ...rest }: Props) {
  return <button type={type} className={`btn btn-${variant} btn-${size}${className ? ` ${className}` : ''}`} {...rest} />
}
