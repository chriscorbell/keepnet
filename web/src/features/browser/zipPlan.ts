import { zipHref } from '../../api/urls'
import { baseName } from '../../app/paths'

/** Proxies commonly reject request lines past ~8 KB, so a zip link longer than this is refused. */
export const MAX_ZIP_URL = 8000

export const ZIP_TOO_LARGE_TITLE =
  'This selection is too large to zip in one go. Select a folder or fewer items.'

interface ZipItem {
  name: string
  path: string
}

/** The folder being browsed, so selecting every entry can zip the folder itself. */
export interface ZipFolder {
  path: string
  /** Number of entries the folder holds. */
  total: number
}

export type ZipPlan = { ok: true; href: string; name: string } | { ok: false }

/**
 * Decides the zip URL and file name for a selection. When every entry of a (non-root)
 * folder is selected, the folder itself is zipped, which keeps Ctrl+A working however
 * many entries there are. Otherwise every path goes in the query, and a URL past
 * {@link MAX_ZIP_URL} characters is refused.
 */
export function planZip(node: string, items: readonly ZipItem[], folder?: ZipFolder): ZipPlan {
  const folderName = folder ? baseName(folder.path) : ''
  if (folder && folderName !== '' && items.length > 1 && items.length === folder.total) {
    const name = `${folderName}.zip`
    return { ok: true, href: zipHref(node, [folder.path], name), name }
  }
  const first = items[0]
  const name = items.length === 1 && first ? `${first.name}.zip` : `${node}-files.zip`
  const href = zipHref(
    node,
    items.map((i) => i.path),
    name,
  )
  return href.length > MAX_ZIP_URL ? { ok: false } : { ok: true, href, name }
}
