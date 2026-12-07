import { Link2, Star } from 'lucide-react'
import type { MouseEvent } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import type { FileEntry } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { CategoryIcon } from './icons'
import { RenameInput } from './RenameInput'
import { offlineTitle, type EntryRename } from './viewTypes'

/**
 * A click on a name never follows its link: the row or tile handles it (a click selects, a
 * double-click opens, a tap on a phone opens). The link stays for what the browser does with
 * links: drag-out, middle-click (which fires no click), and "Save link as" or "Copy link" from the
 * browser's own menu, which Shift+right-click still opens (a plain right-click opens ours).
 */
const keepOnRow = (e: MouseEvent) => e.preventDefault()

interface Props {
  node: string
  entry: FileEntry
  disabled: boolean
  /** Show the category icon before the name. */
  icon?: boolean
  iconSize?: number
  /** Set while this entry is being renamed: the name becomes an input. */
  rename?: EntryRename | null
  /** The entry is starred: a small star follows the name. */
  starred?: boolean
}

/**
 * A file's name is a real download link, a folder's name a router link, so both survive
 * "Save link as", "Open in new tab" and drag-out. A plain click on either only selects (see
 * keepOnRow).
 */
export function EntryName({ node, entry, disabled, icon = true, iconSize = 18, rename = null, starred = false }: Props) {
  const glyph = icon ? <CategoryIcon category={entry.category} size={iconSize} /> : null
  const tail =
    entry.is_symlink || starred ? (
      <>
        {entry.is_symlink && (
          <span
            className="entry-link-badge"
            role="img"
            aria-label="Symbolic link"
            title={entry.link_target ? `Link to ${entry.link_target}` : 'Symbolic link'}
          >
            <Link2 size={13} aria-hidden="true" />
          </span>
        )}
        {starred && (
          <span className="star-badge" data-testid="star-badge" role="img" aria-label="Starred" title="Starred">
            <Star size={12} fill="currentColor" aria-hidden="true" />
          </span>
        )}
      </>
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
          onClick={keepOnRow}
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
        onClick={keepOnRow}
      >
        {entry.name}
      </a>
      {tail}
    </>
  )
}
