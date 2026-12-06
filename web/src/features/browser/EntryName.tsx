import { Link2 } from 'lucide-react'
import type { MouseEvent } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import type { FileEntry } from '../../proto/generated'
import { usePhone } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { recordRecent } from '../library/api'
import { CategoryIcon } from './icons'
import { RenameInput } from './RenameInput'
import { offlineTitle, type EntryRename } from './viewTypes'

/** Clicks with Ctrl, Cmd or Shift are selection gestures, not navigation or downloads. */
const isSelectionClick = (e: MouseEvent) => e.ctrlKey || e.metaKey || e.shiftKey

interface Props {
  node: string
  entry: FileEntry
  disabled: boolean
  /** Show the category icon before the name. */
  icon?: boolean
  iconSize?: number
  /** Set while this entry is being renamed: the name becomes an input. */
  rename?: EntryRename | null
  /** Select mode: a tap toggles the entry, so the name must not navigate or download. */
  selecting?: boolean
}

/**
 * A file's name is a real download link, a folder's name a router link. Both survive
 * "Save link as" and "Open in new tab".
 */
export function EntryName({ node, entry, disabled, icon = true, iconSize = 18, rename = null, selecting = false }: Props) {
  const phone = usePhone()
  const glyph = icon ? <CategoryIcon category={entry.category} size={iconSize} /> : null
  const tail = entry.is_symlink ? (
    <span
      className="entry-link-badge"
      role="img"
      aria-label="Symbolic link"
      title={entry.link_target ? `Link to ${entry.link_target}` : 'Symbolic link'}
    >
      <Link2 size={13} aria-hidden="true" />
    </span>
  ) : null

  if (rename) {
    return (
      <>
        {glyph}
        <RenameInput name={entry.name} isDir={entry.kind === 'dir'} error={rename.error} onCommit={rename.onCommit} onCancel={rename.onCancel} />
        {tail}
      </>
    )
  }
  if (entry.kind === 'dir') {
    return (
      <>
        {glyph}
        <Link
          href={browseHref(node, entry.path)}
          className="entry-name"
          tabIndex={-1}
          draggable={false}
          onClick={(e) => {
            if (isSelectionClick(e) || e.detail > 1 || selecting) e.preventDefault()
          }}
        >
          {entry.name}
        </Link>
        {tail}
      </>
    )
  }
  if (entry.kind === 'other') {
    return (
      <>
        {glyph}
        <span className="entry-name is-plain" title="Not a regular file">
          {entry.name}
        </span>
        {tail}
      </>
    )
  }
  if (disabled) {
    return (
      <>
        {glyph}
        <a
          className="entry-name is-disabled"
          aria-disabled="true"
          aria-description={offlineTitle(node)}
          title={offlineTitle(node)}
          tabIndex={-1}
        >
          {entry.name}
        </a>
        {tail}
      </>
    )
  }
  return (
    <>
      {glyph}
      <a
        className="entry-name"
        href={rawHref(node, entry.path, { download: true })}
        download={entry.name}
        tabIndex={-1}
        onClick={(e) => {
          // Selection gestures and the second click of a double-click must not start more downloads.
          // On a phone a tap opens quick look instead (its header has the download button).
          if (isSelectionClick(e) || e.detail > 1 || phone || selecting) e.preventDefault()
          else recordRecent(node, entry.path, 'downloaded')
        }}
      >
        {entry.name}
      </a>
      {tail}
    </>
  )
}
