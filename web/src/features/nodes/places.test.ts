import { Download, Folder, HardDrive, Home, Network } from 'lucide-react'
import { describe, expect, it } from 'vitest'
import type { Place, Volume } from '../../proto/generated'
import { isShareFs, PLACE_ICONS, placeAt, placesOf } from './places'

const vol = (mount_point: string, over: Partial<Volume> = {}): Volume => ({
  mount_point,
  label: mount_point,
  fs_type: 'ext4',
  total_bytes: 100,
  free_bytes: 50,
  used_bytes: 50,
  removable: false,
  read_only: false,
  ...over,
})

const place = (name: string, path: string, kind: Place['kind'] = 'custom'): Place => ({ name, path, kind })

describe('isShareFs', () => {
  it('knows the network filesystems, in any case', () => {
    for (const t of ['nfs', 'NFS4', 'cifs', 'smb', 'smbfs', 'smb2', 'afpfs', 'fuse.sshfs', '9p', 'webdav']) {
      expect(isShareFs(t), t).toBe(true)
    }
  })
  it('treats local filesystems as disks', () => {
    for (const t of ['ext4', 'apfs', 'NTFS', 'btrfs', 'exfat', '']) expect(isShareFs(t), t).toBe(false)
  })
})

describe('placesOf', () => {
  it('lists the agent places in order, then volumes other than /', () => {
    const list = placesOf({
      places: [place('Home', '/home/alice', 'home'), place('Downloads', '/home/alice/Downloads', 'downloads')],
      volumes: [vol('/'), vol('/mnt/data', { label: 'Data' })],
    })
    expect(list).toEqual([
      { name: 'Home', path: '/home/alice', kind: 'home' },
      { name: 'Downloads', path: '/home/alice/Downloads', kind: 'downloads' },
      { name: 'Data', path: '/mnt/data', kind: 'volume' },
    ])
  })

  it('leaves system mounts (boot, EFI, snaps, macOS system volumes) out', () => {
    const list = placesOf({
      places: [],
      volumes: [vol('/boot'), vol('/boot/efi'), vol('/snap/hello/42'), vol('/System/Volumes/Data'), vol('/bootleg'), vol('/Volumes/Archive')],
    })
    expect(list.map((p) => p.path)).toEqual(['/bootleg', '/Volumes/Archive'])
  })

  it('marks network filesystems as shares', () => {
    const list = placesOf({ places: [], volumes: [vol('/mnt/storage', { label: 'storage', fs_type: 'nfs4' })] })
    expect(list).toEqual([{ name: 'storage', path: '/mnt/storage', kind: 'share' }])
  })

  it('names a volume without a label after its folder, and keeps a drive letter whole', () => {
    const list = placesOf({ places: [], volumes: [vol('/mnt/backup'), vol('/D:', { label: '' }), vol('/Volumes/Photos', { label: 'Photos' })] })
    expect(list.map((p) => p.name)).toEqual(['backup', 'D:', 'Photos'])
  })

  it('lists a path once: a place wins over the volume mounted there, and trailing slashes do not matter', () => {
    const list = placesOf({
      places: [place('Media', '/mnt/data/', 'custom'), place('Again', '/mnt/data', 'custom')],
      volumes: [vol('/mnt/data', { label: 'Data' })],
    })
    expect(list).toEqual([{ name: 'Media', path: '/mnt/data/', kind: 'custom' }])
  })

  it('is empty for a machine that reported nothing', () => {
    expect(placesOf({ places: [], volumes: [] })).toEqual([])
    expect(placesOf({ places: [], volumes: [vol('/')] })).toEqual([])
  })
})

describe('placeAt', () => {
  it('finds the place for a folder', () => {
    const list = placesOf({ places: [place('Home', '/home/alice', 'home')], volumes: [] })
    expect(placeAt(list, '/home/alice')?.name).toBe('Home')
    expect(placeAt(list, '/home/alice/docs')).toBeUndefined()
  })
})

describe('PLACE_ICONS', () => {
  it('has an icon for every kind', () => {
    expect(PLACE_ICONS.home).toBe(Home)
    expect(PLACE_ICONS.downloads).toBe(Download)
    expect(PLACE_ICONS.volume).toBe(HardDrive)
    expect(PLACE_ICONS.share).toBe(Network)
    expect(PLACE_ICONS.custom).toBe(Folder)
    for (const kind of ['desktop', 'documents', 'pictures', 'music', 'videos'] as const) expect(PLACE_ICONS[kind]).toBeTruthy()
  })
})
