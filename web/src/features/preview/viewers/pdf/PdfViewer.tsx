import { AnnotationEditorType, AnnotationMode, getDocument } from 'pdfjs-dist'
import type { PDFDocumentLoadingTask } from 'pdfjs-dist'
import {
  EventBus,
  FindState,
  LinkTarget,
  PDFFindController,
  PDFLinkService,
  PDFViewer,
} from 'pdfjs-dist/web/pdf_viewer.mjs'
import {
  ChevronDown,
  ChevronUp,
  Maximize2,
  MoveHorizontal,
  Search,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Button } from '../../../../ui/Button'
import { Spinner } from '../../../../ui/Spinner'
import { isFindShortcut, viewerOwnsFind } from '../../findShortcut'
import type { ViewerProps } from '../../types'
import { describePdfError } from './pdfErrors'
import { BinaryDataFactory, configurePdfJs, PDFJS_FALLBACK_URL } from './pdfEnv'
import 'pdfjs-dist/web/pdf_viewer.css'
import './pdf.css'

configurePdfJs()

type Status = { kind: 'loading' } | { kind: 'ready' } | { kind: 'error'; message: string }
interface FindUi {
  query: string
  state: number | null
  current: number
  total: number
}
interface Api {
  zoom: (dir: 1 | -1) => void
  fit: () => void
  actual: () => void
  gotoPage: (n: number) => void
  find: (query: string, again: boolean, previous: boolean) => void
  clearFind: () => void
}

const MIN_SCALE = 0.25
const MAX_SCALE = 5

/**
 * PDF viewer on pdf.js's own viewer components: canvas pages, a selectable text layer, link
 * handling and a find controller. Loads `src` with Range/streaming (same origin, with cookies).
 */
export default function PdfViewer({ src, entry }: ViewerProps) {
  const rootRef = useRef<HTMLDivElement>(null)
  const scrollRef = useRef<HTMLDivElement>(null)
  const pagesRef = useRef<HTMLDivElement>(null)
  const findInputRef = useRef<HTMLInputElement>(null)
  const apiRef = useRef<Api | null>(null)
  const [status, setStatus] = useState<Status>({ kind: 'loading' })
  const [attempt, setAttempt] = useState(0)
  const [pageCount, setPageCount] = useState(0)
  const [page, setPage] = useState(1)
  const [pageText, setPageText] = useState('1')
  const [scale, setScale] = useState(1)
  const [find, setFind] = useState<FindUi>({ query: '', state: null, current: 0, total: 0 })

  useEffect(() => {
    const container = scrollRef.current
    const pagesEl = pagesRef.current
    if (!container || !pagesEl) return

    setStatus({ kind: 'loading' })
    setPageCount(0)
    setPage(1)
    setPageText('1')
    setFind({ query: '', state: null, current: 0, total: 0 })

    let fit: 'page-width' | null = 'page-width'
    let closed = false
    const eventBus = new EventBus()
    const linkService = new PDFLinkService({
      eventBus,
      externalLinkTarget: LinkTarget.BLANK,
      externalLinkRel: 'noopener noreferrer',
    })
    const findController = new PDFFindController({ eventBus, linkService })
    const viewer = new PDFViewer({
      container,
      viewer: pagesEl,
      eventBus,
      linkService,
      findController,
      textLayerMode: 1,
      annotationMode: AnnotationMode.ENABLE,
      annotationEditorMode: AnnotationEditorType.DISABLE,
    })
    linkService.setViewer(viewer)

    const setScaleValue = (value: string) => {
      fit = value === 'page-width' ? 'page-width' : null
      viewer.currentScaleValue = value
    }
    const pageToFit = () => {
      if (fit && viewer.pdfDocument) viewer.currentScaleValue = fit
    }

    const task: PDFDocumentLoadingTask = getDocument({
      url: src,
      withCredentials: false, // same origin: cookies are sent either way
      // pdf.js 6 has no eval/new Function code path, so there is no `isEvalSupported` option.
      useWasm: false,
      useWorkerFetch: false,
      BinaryDataFactory,
      cMapUrl: '/pdfjs/cmaps/',
      cMapPacked: true,
      standardFontDataUrl: '/pdfjs/standard_fonts/',
      wasmUrl: PDFJS_FALLBACK_URL,
      enableXfa: false,
    })

    eventBus.on('pagesinit', () => {
      if (closed) return
      setPageCount(viewer.pagesCount)
      setScaleValue('page-width')
      setStatus({ kind: 'ready' })
    })
    eventBus.on('pagechanging', (e: { pageNumber: number }) => {
      setPage(e.pageNumber)
      setPageText(String(e.pageNumber))
    })
    eventBus.on('scalechanging', (e: { scale: number }) => setScale(e.scale))
    const onCount = (e: { matchesCount: { current: number; total: number } }) =>
      setFind((f) => ({ ...f, current: e.matchesCount.current, total: e.matchesCount.total }))
    eventBus.on('updatefindmatchescount', onCount)
    eventBus.on('updatefindcontrolstate', (e: { state: number; matchesCount: { current: number; total: number } }) =>
      setFind((f) => ({ ...f, state: e.state, current: e.matchesCount.current, total: e.matchesCount.total })),
    )

    task.promise.then(
      (doc) => {
        if (closed) return
        viewer.setDocument(doc)
        linkService.setDocument(doc, null)
      },
      (e: unknown) => {
        if (!closed) setStatus({ kind: 'error', message: describePdfError(e) })
      },
    )

    const zoomBy = (dir: 1 | -1) => {
      const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, viewer.currentScale * (dir > 0 ? 1.2 : 1 / 1.2)))
      setScaleValue(String(next))
    }
    apiRef.current = {
      zoom: zoomBy,
      fit: () => setScaleValue('page-width'),
      actual: () => setScaleValue('1'),
      gotoPage: (n) => {
        if (n >= 1 && n <= viewer.pagesCount) viewer.currentPageNumber = n
      },
      find: (query, again, previous) =>
        eventBus.dispatch('find', {
          source: 'keepnet',
          type: again ? 'again' : '',
          query,
          caseSensitive: false,
          entireWord: false,
          highlightAll: true,
          findPrevious: previous,
          matchDiacritics: true,
        }),
      clearFind: () => eventBus.dispatch('findbarclose', { source: 'keepnet' }),
    }

    // Pinch / Ctrl+wheel zoom (trackpad pinch arrives as ctrl+wheel).
    const onWheel = (e: WheelEvent) => {
      if (!(e.ctrlKey || e.metaKey) || e.deltaY === 0) return
      e.preventDefault()
      const factor = Math.exp(-e.deltaY * (e.deltaMode === 0 ? 0.01 : 0.3))
      setScaleValue(String(Math.min(MAX_SCALE, Math.max(MIN_SCALE, viewer.currentScale * factor))))
    }
    container.addEventListener('wheel', onWheel, { passive: false })

    // Two fingers zoom the pages (the browser's own pinch would zoom the whole app).
    let pinch: { gap: number; scale: number } | null = null
    const gap = (e: TouchEvent) => Math.hypot(e.touches[0]!.clientX - e.touches[1]!.clientX, e.touches[0]!.clientY - e.touches[1]!.clientY)
    const onTouchStart = (e: TouchEvent) => {
      pinch = e.touches.length === 2 && viewer.pdfDocument ? { gap: gap(e), scale: viewer.currentScale } : null
    }
    const onTouchMove = (e: TouchEvent) => {
      if (!pinch || e.touches.length !== 2) return
      e.preventDefault()
      setScaleValue(String(Math.min(MAX_SCALE, Math.max(MIN_SCALE, pinch.scale * (gap(e) / pinch.gap)))))
    }
    const onTouchEnd = (e: TouchEvent) => {
      if (e.touches.length < 2) pinch = null
    }
    container.addEventListener('touchstart', onTouchStart, { passive: true })
    container.addEventListener('touchmove', onTouchMove, { passive: false })
    container.addEventListener('touchend', onTouchEnd, { passive: true })
    container.addEventListener('touchcancel', onTouchEnd, { passive: true })
    const observer = new ResizeObserver(pageToFit)
    observer.observe(container)

    return () => {
      closed = true
      apiRef.current = null
      observer.disconnect()
      container.removeEventListener('wheel', onWheel)
      container.removeEventListener('touchstart', onTouchStart)
      container.removeEventListener('touchmove', onTouchMove)
      container.removeEventListener('touchend', onTouchEnd)
      container.removeEventListener('touchcancel', onTouchEnd)
      try {
        viewer.setDocument(null as never)
        linkService.setDocument(null as never)
      } catch {
        // a viewer that never got a document has nothing to reset
      }
      void task.destroy() // also ends the worker this task created
      pagesEl.replaceChildren()
    }
  }, [src, attempt])

  // Ctrl/Cmd+F goes to our find box: the browser's find can't see pages that aren't rendered.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!isFindShortcut(e) || e.defaultPrevented) return
      if (!apiRef.current || !viewerOwnsFind(rootRef.current, document.activeElement)) return
      e.preventDefault()
      findInputRef.current?.focus()
      findInputRef.current?.select()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])

  const ready = status.kind === 'ready'
  const noMatch = find.state === FindState.NOT_FOUND && find.query !== ''
  const countLabel = find.query === '' ? '' : noMatch ? 'No matches' : find.total > 0 ? `${find.current} of ${find.total}` : find.state === FindState.PENDING ? 'Searching…' : ''

  return (
    <div ref={rootRef} className="pdf-viewer" data-quicklook-content>
      <div className="pdf-bar" role="toolbar" aria-label="PDF tools">
        <div className="pdf-group pdf-find">
          <Search size={15} aria-hidden="true" className="pdf-find-icon" />
          <input
            ref={findInputRef}
            type="search"
            className="pdf-find-input"
            placeholder="Find in PDF"
            aria-label="Find in PDF"
            disabled={!ready}
            value={find.query}
            onChange={(e) => {
              const query = e.target.value
              setFind((f) => ({ ...f, query }))
              if (query === '') apiRef.current?.clearFind()
              else apiRef.current?.find(query, false, false)
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                // Escape empties a search first and only then closes quick look (the search field
                // would otherwise clear itself without telling the viewer).
                if (find.query === '') return
                e.preventDefault()
                setFind({ query: '', state: null, current: 0, total: 0 })
                apiRef.current?.clearFind()
                return
              }
              if (e.key !== 'Enter') return
              e.preventDefault()
              if (find.query) apiRef.current?.find(find.query, true, e.shiftKey)
            }}
          />
          <span className="pdf-find-count" aria-live="polite">
            {countLabel}
          </span>
          <button
            type="button"
            className="icon-btn"
            aria-label="Previous match"
            title="Previous match (Shift+Enter)"
            disabled={!ready || find.query === ''}
            onClick={() => apiRef.current?.find(find.query, true, true)}
          >
            <ChevronUp size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label="Next match"
            title="Next match (Enter)"
            disabled={!ready || find.query === ''}
            onClick={() => apiRef.current?.find(find.query, true, false)}
          >
            <ChevronDown size={16} aria-hidden="true" />
          </button>
          {find.query !== '' && (
            <button
              type="button"
              className="icon-btn"
              aria-label="Clear search"
              onClick={() => {
                setFind({ query: '', state: null, current: 0, total: 0 })
                apiRef.current?.clearFind()
                findInputRef.current?.focus()
              }}
            >
              <X size={15} aria-hidden="true" />
            </button>
          )}
        </div>
        <div className="pdf-group pdf-pages">
          <input
            className="pdf-page-input"
            inputMode="numeric"
            aria-label="Page number"
            disabled={!ready}
            value={pageText}
            onChange={(e) => setPageText(e.target.value.replace(/\D/g, ''))}
            onBlur={() => setPageText(String(page))}
            onKeyDown={(e) => {
              if (e.key !== 'Enter') return
              e.preventDefault()
              apiRef.current?.gotoPage(Number(pageText))
              ;(e.target as HTMLInputElement).blur()
            }}
          />
          <span className="pdf-page-total">/ {pageCount || '–'}</span>
        </div>
        <div className="pdf-group pdf-zoom">
          <button type="button" className="icon-btn" aria-label="Zoom out" title="Zoom out" disabled={!ready} onClick={() => apiRef.current?.zoom(-1)}>
            <ZoomOut size={16} aria-hidden="true" />
          </button>
          <span className="pdf-scale" aria-label="Zoom level">
            {Math.round(scale * 100)}%
          </span>
          <button type="button" className="icon-btn" aria-label="Zoom in" title="Zoom in" disabled={!ready} onClick={() => apiRef.current?.zoom(1)}>
            <ZoomIn size={16} aria-hidden="true" />
          </button>
          <button type="button" className="icon-btn" aria-label="Fit width" title="Fit width" disabled={!ready} onClick={() => apiRef.current?.fit()}>
            <MoveHorizontal size={16} aria-hidden="true" />
          </button>
          <button type="button" className="icon-btn" aria-label="Actual size" title="Actual size (100%)" disabled={!ready} onClick={() => apiRef.current?.actual()}>
            <Maximize2 size={15} aria-hidden="true" />
          </button>
        </div>
      </div>
      <div className="pdf-stage">
        <div ref={scrollRef} className="pdf-scroll" tabIndex={0} aria-label={`${entry.name}, PDF pages`}>
          <div ref={pagesRef} className="pdfViewer" />
        </div>
        {status.kind === 'loading' && (
          <div className="pdf-state">
            <Spinner label="Loading PDF" />
          </div>
        )}
        {status.kind === 'error' && (
          <div className="pdf-state is-error" role="alert">
            <p>{status.message}</p>
            <Button size="sm" onClick={() => setAttempt((n) => n + 1)}>
              Try again
            </Button>
          </div>
        )}
      </div>
    </div>
  )
}
