import { useEffect } from 'react'

/** What stays usable over the viewer: the notices (and their Undo buttons). */
const KEEP = '.notice-stack, [data-keep-active]'

/**
 * While the viewer is open the page behind it can't be reached: neither with Tab nor with a screen
 * reader's cursor. Marks everything that is not on the way from the page root down to `ref`'s
 * element as `inert`: its siblings, and the siblings of each of its ancestors. Dialogs, menus and
 * sheets open later in portals, so they are not affected; notices stay live.
 */
export function useInertBackground(ref: { current: HTMLElement | null }) {
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const marked: Element[] = []
    for (let node: Element = el; node !== document.body && node.parentElement; node = node.parentElement) {
      for (const sibling of node.parentElement.children) {
        if (sibling === node || sibling.hasAttribute('inert') || sibling.matches(KEEP)) continue
        sibling.setAttribute('inert', '')
        marked.push(sibling)
      }
    }
    return () => {
      for (const sibling of marked) sibling.removeAttribute('inert')
    }
  }, [ref])
}
