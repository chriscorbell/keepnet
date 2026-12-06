import { describe, expect, it } from 'vitest'
import type { PreviewCapabilities, PreviewKind } from '../../proto/generated'
import { entry } from '../browser/testData'
import { canOpenRaw, chooseViewer, featureNote, viewerSrc } from './viewerChoice'

describe('chooseViewer', () => {
  const cases: [PreviewKind, string][] = [
    ['image', 'image'],
    ['converted_image', 'image'],
    ['video', 'media'],
    ['audio', 'media'],
    ['pdf', 'pdf'],
    ['office', 'pdf'],
    ['markdown', 'markdown'],
    ['text', 'text'],
    ['none', 'metadata'],
  ]
  it.each(cases)('%s opens the %s viewer', (kind, viewer) => {
    expect(chooseViewer({ kind })).toBe(viewer)
  })

  it('shows the metadata panel when the hub says a preview is unavailable', () => {
    expect(chooseViewer({ kind: 'office', unavailable: 'Office previews need LibreOffice' })).toBe('metadata')
    expect(chooseViewer({ kind: 'text', unavailable: 'Too large' })).toBe('metadata')
  })
})

describe('viewerSrc', () => {
  const file = entry('photo one.heic', { size: 1234, mtime_ms: 99 }, '/pics')
  it('uses the raw file for most kinds', () => {
    expect(viewerSrc('node-a', file, { kind: 'image' })).toBe('/api/v1/nodes/node-a/raw/pics/photo%20one.heic')
    expect(viewerSrc('node-a', file, { kind: 'pdf' })).toBe('/api/v1/nodes/node-a/raw/pics/photo%20one.heic')
  })
  it('uses the converted image and the converted PDF, versioned by size and mtime', () => {
    expect(viewerSrc('node-a', file, { kind: 'converted_image' })).toBe(
      '/api/v1/nodes/node-a/preview/image/pics/photo%20one.heic?v=1234-99',
    )
    expect(viewerSrc('node-a', file, { kind: 'office' })).toBe(
      '/api/v1/nodes/node-a/preview/pdf/pics/photo%20one.heic?v=1234-99',
    )
  })
})

describe('canOpenRaw', () => {
  it('is for kinds the browser can show itself', () => {
    expect(canOpenRaw('image')).toBe(true)
    expect(canOpenRaw('pdf')).toBe(false)
    expect(canOpenRaw('converted_image')).toBe(false)
    expect(canOpenRaw('office')).toBe(false)
  })
})

describe('featureNote', () => {
  const caps = (disabled: PreviewCapabilities['disabled']) => ({ disabled }) as PreviewCapabilities
  it('explains an office type when the feature is off', () => {
    expect(featureNote('office', caps([{ feature: 'office', reason: 'No LibreOffice here' }]))).toBe('No LibreOffice here')
    expect(featureNote('office', caps([]))).toBeNull()
  })
  it('only speaks for converted images when every format is off', () => {
    const one = caps([{ feature: 'heic', reason: 'no heif' }])
    expect(featureNote('converted_image', one)).toBeNull()
    const all = caps(['heic', 'raw', 'tiff', 'psd'].map((feature) => ({ feature, reason: 'no vips' })) as PreviewCapabilities['disabled'])
    expect(featureNote('converted_image', all)).toBe('no vips')
  })
})
