import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { entry } from '../../../browser/testData'
import type { PreviewCapabilities, PreviewInfo } from '../../../../proto/generated'
import type { ViewerProps } from '../../types'

// pdf.js needs a real canvas and worker; these tests are about the toolbar, so the viewer
// components are stand-ins. The event bus is real enough to drive the viewer's own handlers.
const pdf = vi.hoisted(() => ({
  buses: [] as { dispatch: (name: string, data?: unknown) => void; sent: { name: string; data: unknown }[] }[],
}))

vi.mock('pdfjs-dist', () => ({
  AnnotationEditorType: { DISABLE: 0 },
  AnnotationMode: { ENABLE: 1 },
  getDocument: () => ({ promise: new Promise(() => undefined), destroy: () => Promise.resolve() }),
}))
vi.mock('pdfjs-dist/web/pdf_viewer.mjs', () => {
  class EventBus {
    handlers = new Map<string, ((data: never) => void)[]>()
    sent: { name: string; data: unknown }[] = []
    constructor() {
      pdf.buses.push(this)
    }
    on(name: string, fn: (data: never) => void) {
      this.handlers.set(name, [...(this.handlers.get(name) ?? []), fn])
    }
    dispatch(name: string, data?: unknown) {
      this.sent.push({ name, data })
      for (const fn of this.handlers.get(name) ?? []) fn(data as never)
    }
  }
  class PDFLinkService {
    setViewer() {}
    setDocument() {}
  }
  class PDFFindController {}
  class PDFViewer {
    pagesCount = 3
    currentScale = 1
    pdfDocument = null
    currentScaleValue = 'page-width'
    currentPageNumber = 1
    setDocument() {}
  }
  return { EventBus, PDFLinkService, PDFFindController, PDFViewer, FindState: { NOT_FOUND: 1, PENDING: 3 }, LinkTarget: { BLANK: 2 } }
})
vi.mock('./pdfEnv', () => ({ configurePdfJs: () => undefined, BinaryDataFactory: class {}, PDFJS_FALLBACK_URL: '/pdfjs/wasm/' }))

const { default: PdfViewer } = await import('./PdfViewer')

const caps: PreviewCapabilities = {
  tools: [],
  enabled: [],
  disabled: [],
  hw_accel: 'none',
  thumbnail_extensions: [],
  thumbnail_px: 320,
  text_chunk_bytes: 524288,
  text_edit_max_bytes: 2097152,
}

function props(): ViewerProps {
  const file = entry('doc.pdf', { size: 100 }, '/data')
  const info: PreviewInfo = { node: 'node-a', entry: file, kind: 'pdf', thumbnail: true }
  return { node: 'node-a', entry: file, info, capabilities: caps, src: '/api/v1/nodes/node-a/raw/data/doc.pdf' }
}

beforeEach(() => {
  pdf.buses.length = 0
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} unobserve() {} })
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

async function ready() {
  const utils = render(<PdfViewer {...props()} />)
  act(() => pdf.buses[0]!.dispatch('pagesinit'))
  const input = (await screen.findByLabelText('Find in PDF')) as HTMLInputElement
  return { ...utils, input }
}

const escape = (target: Element) => {
  const e = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
  act(() => void target.dispatchEvent(e))
  return e
}

describe('PdfViewer find', () => {
  it('Escape in a non-empty find box clears it and keeps quick look open', async () => {
    const { input } = await ready()
    fireEvent.change(input, { target: { value: 'invoice' } })
    expect(input.value).toBe('invoice')
    expect(pdf.buses[0]!.sent.some((m) => m.name === 'find')).toBe(true)

    const e = escape(input)
    expect(e.defaultPrevented).toBe(true)
    expect(input.value).toBe('')
    expect(pdf.buses[0]!.sent.some((m) => m.name === 'findbarclose')).toBe(true)
  })

  it('Escape in an empty find box is left for quick look to close on', async () => {
    const { input } = await ready()
    const e = escape(input)
    expect(e.defaultPrevented).toBe(false)
  })

  it('Ctrl/Cmd+F while the file list has focus goes to the find box, not the browser', async () => {
    const { input } = await ready()
    const list = document.createElement('div')
    list.tabIndex = 0
    list.setAttribute('data-focus-scope', 'files')
    document.body.append(list)
    list.focus()
    const e = new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true })
    act(() => void list.dispatchEvent(e))
    expect(e.defaultPrevented).toBe(true)
    expect(document.activeElement).toBe(input)
    list.remove()
  })

  it('leaves the browser’s find alone when focus is in some other field', async () => {
    await ready()
    const other = document.createElement('input')
    document.body.append(other)
    other.focus()
    const e = new KeyboardEvent('keydown', { key: 'f', metaKey: true, bubbles: true, cancelable: true })
    act(() => void other.dispatchEvent(e))
    expect(e.defaultPrevented).toBe(false)
    other.remove()
  })
})
