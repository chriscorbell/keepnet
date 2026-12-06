import { lazy, Suspense } from 'react'
import type { DetailsPaneProps } from '../details/DetailsPane'
import type { DetailsSheetProps } from '../details/DetailsSheet'

// The Details UI is loaded the first time it is shown, so it stays out of the first page load.
const Pane = lazy(() => import('../details/DetailsPane').then((m) => ({ default: m.DetailsPane })))
const Sheet = lazy(() => import('../details/DetailsSheet').then((m) => ({ default: m.DetailsSheet })))

export function DetailsPane(props: DetailsPaneProps) {
  return (
    <Suspense fallback={null}>
      <Pane {...props} />
    </Suspense>
  )
}

export function DetailsSheet(props: DetailsSheetProps) {
  return (
    <Suspense fallback={null}>
      <Sheet {...props} />
    </Suspense>
  )
}
