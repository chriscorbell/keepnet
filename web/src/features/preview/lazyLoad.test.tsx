import { cleanup, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetCapabilities } from './capabilities'
import { mockHub, mount, press, installLayoutBox } from './testHub'

// Each heavy viewer module's factory runs the first time something imports it, so these counters
// show exactly when quick look pulls a viewer in. (This lives in its own file so the module
// registry starts empty.)
const loaded = vi.hoisted(() => ({ pdf: 0, text: 0, markdown: 0 }))
vi.mock('./viewers/pdf/PdfViewer', () => {
  loaded.pdf++
  return { default: () => <div data-testid="pdf-viewer" /> }
})
vi.mock('./viewers/text/TextViewer', () => {
  loaded.text++
  return { default: () => <div data-testid="text-viewer" /> }
})
vi.mock('./viewers/markdown/MarkdownViewer', () => {
  loaded.markdown++
  return { default: () => <div data-testid="markdown-viewer" /> }
})

installLayoutBox()

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('lazy viewers', () => {
  it('does not import a heavy viewer until a file needs it', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(loaded).toEqual({ pdf: 0, text: 0, markdown: 0 })

    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    expect(await screen.findByTestId('image-viewer')).toBeTruthy()
    expect(loaded).toEqual({ pdf: 0, text: 0, markdown: 0 })

    press('ArrowDown')
    expect(await screen.findByTestId('text-viewer')).toBeTruthy()
    expect(loaded).toEqual({ pdf: 0, text: 1, markdown: 0 })

    press('ArrowDown')
    expect(await screen.findByTestId('pdf-viewer')).toBeTruthy()
    expect(loaded).toEqual({ pdf: 1, text: 1, markdown: 0 })
  })
})
