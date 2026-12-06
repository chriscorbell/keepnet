import { Download, Info } from 'lucide-react'
import type { ReactNode } from 'react'
import { rawHref, zipHref } from '../../../api/urls'
import { CATEGORY_LABEL, formatDate, formatSize } from '../../../app/format'
import type { FileEntry } from '../../../proto/generated'
import { CategoryIcon } from '../../browser/icons'

interface Props {
  node: string
  entry: FileEntry
  /** Why there is no preview, or what went wrong. */
  message?: ReactNode
  tone?: 'info' | 'error'
  /** The node is offline: nothing can be downloaded. */
  offline?: boolean
}

/** Facts about a file or folder plus a download button: the fallback for everything that can't be previewed. */
export function MetadataPanel({ node, entry, message, tone = 'info', offline = false }: Props) {
  const isDir = entry.kind === 'dir'
  const download =
    offline || entry.kind === 'other'
      ? null
      : isDir
        ? { href: zipHref(node, [entry.path], `${entry.name}.zip`), name: `${entry.name}.zip`, label: 'Download as zip' }
        : { href: rawHref(node, entry.path, { download: true }), name: entry.name, label: 'Download' }

  const rows: [string, ReactNode][] = [
    ['Kind', isDir ? 'Folder' : entry.kind === 'other' ? 'Special file' : CATEGORY_LABEL[entry.category]],
    ...(isDir ? [] : ([['Size', `${formatSize(entry.size)} (${entry.size.toLocaleString()} bytes)`]] as [string, ReactNode][])),
    ['Modified', formatDate(entry.mtime_ms)],
    ['Node', node],
    ['Path', <span className="meta-path">{entry.path}</span>],
    ...(entry.is_symlink ? ([['Link target', <span className="meta-path">{entry.link_target ?? 'unknown'}</span>]] as [string, ReactNode][]) : []),
  ]

  return (
    <div className="meta" data-testid="preview-metadata">
      <div className="meta-icon">
        <CategoryIcon category={entry.category} size={56} strokeWidth={1.25} />
      </div>
      <h3 className="meta-name">{entry.name}</h3>
      {message && (
        <p className={`meta-note${tone === 'error' ? ' is-error' : ''}`} role={tone === 'error' ? 'alert' : 'status'} data-testid="preview-message">
          <Info size={15} aria-hidden="true" />
          <span>{message}</span>
        </p>
      )}
      <dl className="meta-list">
        {rows.map(([label, value]) => (
          <div key={label} className="meta-row">
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      {download && (
        <a className="btn btn-primary btn-md meta-download" href={download.href} download={download.name} data-testid="preview-download-button">
          <Download size={16} aria-hidden="true" />
          {download.label}
        </a>
      )}
      {offline && <p className="muted">This node is offline, so the file can’t be downloaded right now.</p>}
    </div>
  )
}
