import { lazy } from 'react'

// The heavy viewers (pdf.js, CodeMirror, marked and DOMPurify) are separate chunks that load the
// first time a file needs them. Keep these as dynamic imports: a static import anywhere in the
// app's entry graph would pull them into the initial download (lazy.test.ts checks).
export const PdfViewer = lazy(() => import('./viewers/pdf/PdfViewer'))
export const TextViewer = lazy(() => import('./viewers/text/TextViewer'))
export const MarkdownViewer = lazy(() => import('./viewers/markdown/MarkdownViewer'))
