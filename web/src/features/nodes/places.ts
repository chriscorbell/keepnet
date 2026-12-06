import {
  Download,
  FileText,
  Folder,
  HardDrive,
  Home,
  Image,
  Monitor,
  Music,
  Network,
  Video,
  type LucideIcon,
} from 'lucide-react'
import { baseName } from '../../app/paths'
import type { NodeSummary, PlaceKind, Volume } from '../../proto/generated'

/** What a place is: an agent place's kind, or a mounted disk or network share from the node's volumes. */
export type PlaceLinkKind = PlaceKind | 'volume' | 'share'

export interface PlaceLink {
  name: string
  /** Wire path of the folder. */
  path: string
  kind: PlaceLinkKind
}

/** Filesystem types (lower case) that mean a network share rather than a local disk. */
const SHARE_FS_TYPES: ReadonlySet<string> = new Set([
  'nfs',
  'nfs3',
  'nfs4',
  'cifs',
  'smb',
  'smb2',
  'smb3',
  'smbfs',
  'afp',
  'afpfs',
  'fuse.sshfs',
  'sshfs',
  '9p',
  'webdav',
  'davfs',
  'fuse.davfs',
])

/** Whether a volume's filesystem type (as the OS reports it) is a network filesystem. */
export function isShareFs(fsType: string): boolean {
  return SHARE_FS_TYPES.has(fsType.trim().toLowerCase())
}

/** The Lucide icon for each kind of place. */
export const PLACE_ICONS: Record<PlaceLinkKind, LucideIcon> = {
  home: Home,
  desktop: Monitor,
  documents: FileText,
  downloads: Download,
  pictures: Image,
  music: Music,
  videos: Video,
  custom: Folder,
  volume: HardDrive,
  share: Network,
}

/** A path without its trailing slashes, so `/data/` and `/data` count as the same place. */
function samePathKey(path: string): string {
  const trimmed = path.replace(/\/+$/, '')
  return trimmed === '' ? '/' : trimmed
}

function volumeName(v: Volume): string {
  const label = v.label.trim()
  // The agent falls back to the mount point when a volume has no label of its own.
  if (label === '' || label.startsWith('/')) return baseName(v.mount_point) || v.mount_point
  return label
}

/**
 * The shortcuts under a machine in the sidebar: the places its agent reports (home, the usual
 * folders, the owner's own), then its volumes other than `/` (network filesystems as shares).
 * A path appears once, the first time it is listed.
 */
/**
 * Mounts that hold the system, not files someone browses to: the boot and EFI partitions, snap
 * packages, and macOS's own system volumes. They stay in the volume list (with their disk use),
 * just not among the places.
 */
const SYSTEM_MOUNTS = /^\/(boot|efi|snap|run|System\/Volumes|private\/var\/vm)(\/|$)/i

export function isSystemMount(mountPoint: string): boolean {
  return SYSTEM_MOUNTS.test(mountPoint)
}

export function placesOf(node: Pick<NodeSummary, 'places' | 'volumes'>): PlaceLink[] {
  const seen = new Set<string>()
  const out: PlaceLink[] = []
  const add = (link: PlaceLink) => {
    const key = samePathKey(link.path)
    if (seen.has(key)) return
    seen.add(key)
    out.push(link)
  }
  for (const p of node.places ?? []) add({ name: p.name, path: p.path, kind: p.kind })
  for (const v of node.volumes ?? []) {
    if (samePathKey(v.mount_point) === '/' || isSystemMount(v.mount_point)) continue
    add({ name: volumeName(v), path: v.mount_point, kind: isShareFs(v.fs_type) ? 'share' : 'volume' })
  }
  return out
}

/** The place whose folder is `path`, if one is. */
export function placeAt(places: readonly PlaceLink[], path: string): PlaceLink | undefined {
  const key = samePathKey(path)
  return places.find((p) => samePathKey(p.path) === key)
}
