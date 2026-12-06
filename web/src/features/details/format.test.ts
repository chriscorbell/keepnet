import { describe, expect, it } from 'vitest'
import {
  describeCounts,
  formatCodecs,
  formatDimensions,
  formatDuration,
  formatMode,
  formatOctal,
  itemCountLabel,
  selectionTotals,
  typeLabel,
} from './format'

describe('formatMode', () => {
  it('prints the nine permission characters', () => {
    expect(formatMode(0o644)).toBe('rw-r--r--')
    expect(formatMode(0o755)).toBe('rwxr-xr-x')
    expect(formatMode(0o600)).toBe('rw-------')
    expect(formatMode(0)).toBe('---------')
  })
  it('shows setuid, setgid and sticky like ls', () => {
    expect(formatMode(0o4755)).toBe('rwsr-xr-x')
    expect(formatMode(0o4644)).toBe('rwSr--r--')
    expect(formatMode(0o2755)).toBe('rwxr-sr-x')
    expect(formatMode(0o1777)).toBe('rwxrwxrwt')
    expect(formatMode(0o1776)).toBe('rwxrwxrwT')
  })
  it('ignores the file type bits', () => {
    expect(formatMode(0o100644)).toBe('rw-r--r--')
    expect(formatOctal(0o100644)).toBe('644')
    expect(formatOctal(0o7)).toBe('007')
  })
})

describe('formatDuration', () => {
  it('uses m:ss under an hour and h:mm:ss above', () => {
    expect(formatDuration(0)).toBe('0:00')
    expect(formatDuration(65_000)).toBe('1:05')
    expect(formatDuration(3_723_000)).toBe('1:02:03')
    expect(formatDuration(59_600)).toBe('1:00')
  })
  it('gives a dash for nonsense', () => {
    expect(formatDuration(-1)).toBe('—')
    expect(formatDuration(Number.NaN)).toBe('—')
  })
})

describe('formatDimensions and formatCodecs', () => {
  it('joins width and height', () => {
    expect(formatDimensions(1920, 1080)).toBe('1920 × 1080')
    expect(formatDimensions(1920, undefined)).toBeNull()
    expect(formatDimensions(0, 0)).toBeNull()
  })
  it('lists the codecs found', () => {
    expect(formatCodecs({ video_codec: 'h264', audio_codec: 'aac' })).toBe('h264, aac')
    expect(formatCodecs({ audio_codec: 'opus' })).toBe('opus')
    expect(formatCodecs({})).toBeNull()
  })
})

describe('typeLabel', () => {
  it('names folders, special files and links', () => {
    expect(typeLabel({ kind: 'dir', category: 'folder', name: 'docs' })).toBe('Folder')
    expect(typeLabel({ kind: 'other', category: 'other', name: 'sock' })).toBe('Special file')
    expect(typeLabel({ kind: 'dir', category: 'folder', name: 'x', is_symlink: true })).toBe('Folder (link)')
  })
  it('puts the extension in front of the category', () => {
    expect(typeLabel({ kind: 'file', category: 'image', name: 'photo.png' })).toBe('PNG image')
    expect(typeLabel({ kind: 'file', category: 'document', name: 'a.pdf' })).toBe('PDF document')
    expect(typeLabel({ kind: 'file', category: 'other', name: 'data.bin' })).toBe('BIN file')
    expect(typeLabel({ kind: 'file', category: 'other', name: 'Makefile' })).toBe('File')
    expect(typeLabel({ kind: 'file', category: 'other', name: '.env' })).toBe('File')
  })
})

describe('selection totals', () => {
  it('adds up files and counts folders without sizing them', () => {
    const t = selectionTotals([
      { kind: 'file', size: 1000 },
      { kind: 'file', size: 24 },
      { kind: 'dir', size: 4096 },
    ])
    expect(t).toEqual({ files: 2, folders: 1, bytes: 1024 })
    expect(describeCounts(t)).toBe('2 files, 1 folder')
    expect(describeCounts({ files: 0, folders: 3 })).toBe('3 folders')
    expect(describeCounts({ files: 1, folders: 0 })).toBe('1 file')
  })
  it('counts items', () => {
    expect(itemCountLabel(1)).toBe('1 item')
    expect(itemCountLabel(1200)).toBe('1,200 items')
  })
})
