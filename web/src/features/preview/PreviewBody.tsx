import { Component, Suspense, type ReactNode } from 'react'
import { describeError } from '../../api/client'
import type { FileEntry } from '../../proto/generated'
import { Spinner } from '../../ui/Spinner'
import { disabledReason, type CapabilitiesState } from './capabilities'
import { MarkdownViewer, PdfViewer, TextViewer } from './lazyViewers'
import type { InfoState } from './usePreviewInfo'
import type { ViewerProps } from './types'
import { chooseViewer, featureNote, viewerSrc, type ViewerId } from './viewerChoice'
import { ImageViewer } from './viewers/ImageViewer'
import { MediaViewer } from './viewers/MediaViewer'
import { MetadataPanel } from './viewers/MetadataPanel'

const VIEWERS: Record<Exclude<ViewerId, 'metadata'>, (props: ViewerProps) => ReactNode> = {
  image: (p) => <ImageViewer {...p} />,
  media: (p) => <MediaViewer {...p} />,
  pdf: (p) => <PdfViewer {...p} />,
  text: (p) => <TextViewer {...p} />,
  markdown: (p) => <MarkdownViewer {...p} />,
}

/** Catches a viewer chunk that fails to load (the hub restarted with a new build, the network dropped). */
class ViewerBoundary extends Component<{ fallback: ReactNode; children: ReactNode }, { failed: boolean }> {
  state = { failed: false }
  static getDerivedStateFromError() {
    return { failed: true }
  }
  render() {
    return this.state.failed ? this.props.fallback : this.props.children
  }
}

interface Props {
  node: string
  entry: FileEntry
  info: InfoState
  capabilities: CapabilitiesState
  /** The node is offline: only what's already known can be shown. */
  offline: boolean
  /** Saves edited text; set only when the file can be written. */
  onSave?: ViewerProps['onSave']
  /** Why `onSave` is missing, as a short phrase. */
  readOnlyReason?: string | null
  onDirtyChange?: ViewerProps['onDirtyChange']
  /** Unsaved edits are open: keep the viewer mounted even when the node drops, and say why saving is off. */
  saveBlockedReason?: string | null
  keepViewer?: boolean
}

/** Picks and renders the viewer for a file. Folders, special files and failures get the metadata panel. */
export function PreviewBody({ node, entry, info, capabilities, offline, onSave, readOnlyReason, onDirtyChange, saveBlockedReason, keepViewer = false }: Props) {
  if (entry.kind === 'dir') return <MetadataPanel node={node} entry={entry} offline={offline} />
  if (entry.kind === 'other') {
    return <MetadataPanel node={node} entry={entry} message="This isn’t a regular file, so there’s nothing to preview." offline={offline} />
  }
  if (offline && !keepViewer) {
    return <MetadataPanel node={node} entry={entry} message="This node is offline, so previews aren’t available." offline />
  }
  if (info.status === 'idle' || info.status === 'loading' || (info.status === 'ready' && chooseViewer(info.info) !== 'metadata' && capabilities.status !== 'ready' && capabilities.status !== 'error')) {
    return (
      <div className="ql-center">
        <Spinner label="Loading preview" />
      </div>
    )
  }
  if (info.status === 'error') {
    return <MetadataPanel node={node} entry={entry} tone="error" message={describeError(info.error)} />
  }

  const { info: data } = info
  const caps = capabilities.status === 'ready' ? capabilities.caps : undefined
  const viewer = chooseViewer(data)
  if (viewer === 'metadata') {
    const note = data.unavailable ?? featureNote(data.kind, caps) ?? undefined
    return <MetadataPanel node={node} entry={entry} message={note} />
  }
  if (!caps) {
    // The viewers read limits (chunk size) from the capabilities; without them there's nothing to show.
    return <MetadataPanel node={node} entry={entry} tone="error" message="Couldn’t load this hub’s preview settings." />
  }

  const props: ViewerProps = { node, entry, info: data, capabilities: caps, src: viewerSrc(node, entry, data), onSave, readOnlyReason, onDirtyChange, saveBlockedReason }
  const reason = viewer === 'pdf' && data.kind === 'office' ? disabledReason(caps, 'office') : null
  if (reason) return <MetadataPanel node={node} entry={entry} message={reason} />
  const fallback = <MetadataPanel node={node} entry={entry} tone="error" message="Couldn’t load the viewer. Reload the page and try again." />
  return (
    <ViewerBoundary key={`${entry.path}:${entry.size}:${entry.mtime_ms ?? 0}`} fallback={fallback}>
      <Suspense
        fallback={
          <div className="ql-center">
            <Spinner label="Loading viewer" />
          </div>
        }
      >
        {VIEWERS[viewer](props)}
      </Suspense>
    </ViewerBoundary>
  )
}
