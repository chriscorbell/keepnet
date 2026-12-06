import {
  File,
  FileArchive,
  FileAudio,
  FileCode,
  FileImage,
  FileText,
  FileVideo,
  Folder,
  type LucideIcon,
} from 'lucide-react'
import type { FileCategory } from '../../proto/generated'

const ICONS: Record<FileCategory, LucideIcon> = {
  folder: Folder,
  image: FileImage,
  video: FileVideo,
  audio: FileAudio,
  document: FileText,
  code: FileCode,
  archive: FileArchive,
  other: File,
}

/** The Lucide icon for a file category, colored by category. */
export function CategoryIcon({ category, size, strokeWidth = 1.75 }: { category: FileCategory; size: number; strokeWidth?: number }) {
  const Icon = ICONS[category]
  return <Icon size={size} strokeWidth={strokeWidth} className={`entry-icon cat-${category}`} aria-hidden="true" />
}
