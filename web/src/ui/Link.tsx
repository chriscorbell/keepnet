import type { AnchorHTMLAttributes, MouseEvent } from 'react'
import { navigate } from '../app/location'

type Props = AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }

/** An `<a>` that navigates in-app on a plain click and leaves modified clicks to the browser. */
export function Link({ href, onClick, ...rest }: Props) {
  const handle = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e)
    if (
      e.defaultPrevented ||
      e.button !== 0 ||
      e.metaKey ||
      e.ctrlKey ||
      e.shiftKey ||
      e.altKey ||
      (rest.target && rest.target !== '_self') ||
      rest.download !== undefined
    ) {
      return
    }
    e.preventDefault()
    navigate(href)
  }
  return <a href={href} onClick={handle} {...rest} />
}
