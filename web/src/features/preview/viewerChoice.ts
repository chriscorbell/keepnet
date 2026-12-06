import { previewImageHref, previewPdfHref, rawHref } from '../../api/urls'
import type { FileEntry, PreviewCapabilities, PreviewFeature, PreviewInfo, PreviewKind } from '../../proto/generated'

export type ViewerId = 'image' | 'media' | 'pdf' | 'text' | 'markdown' | 'metadata'

/** The viewer for a preview kind. Anything the hub says it can't show falls back to the metadata panel. */
export function chooseViewer(info: Pick<PreviewInfo, 'kind' | 'unavailable'>): ViewerId {
  if (info.unavailable) return 'metadata'
  const byKind: Record<PreviewKind, ViewerId> = {
    image: 'image',
    converted_image: 'image',
    video: 'media',
    audio: 'media',
    pdf: 'pdf',
    office: 'pdf',
    markdown: 'markdown',
    text: 'text',
    none: 'metadata',
  }
  return byKind[info.kind]
}

/** The URL of the bytes a viewer shows: the raw file, or the hub's converted version. */
export function viewerSrc(node: string, entry: FileEntry, info: Pick<PreviewInfo, 'kind'>): string {
  if (info.kind === 'converted_image') return previewImageHref(node, entry)
  if (info.kind === 'office') return previewPdfHref(node, entry)
  return rawHref(node, entry.path)
}

/**
 * Whether "open in a new tab" makes sense: the browser can show the raw bytes itself. PDFs are
 * left out: raw responses carry `CSP: sandbox`, which stops Chrome's built-in PDF viewer, so the
 * tab would offer nothing the download button doesn't.
 */
export function canOpenRaw(kind: PreviewKind): boolean {
  return kind === 'image' || kind === 'video' || kind === 'audio'
}

const FEATURE_BY_KIND: Partial<Record<PreviewKind, PreviewFeature[]>> = {
  converted_image: ['heic', 'raw', 'tiff', 'psd'],
  office: ['office'],
  video: ['video_transcode'],
  audio: ['video_transcode'],
}

/** The hub's reason a kind of preview is turned off, if it says so (for kinds whose features are all disabled). */
export function featureNote(kind: PreviewKind, caps: PreviewCapabilities | undefined): string | null {
  const features = FEATURE_BY_KIND[kind]
  if (!features || !caps) return null
  const reasons = features.map((f) => caps.disabled.find((d) => d.feature === f)?.reason)
  // Converted images are four features: only say something when all of them are off.
  return reasons.every((r) => r) ? (reasons[0] ?? null) : null
}
