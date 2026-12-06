import { cleanup, render } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { TransferProvider, useTransfers } from './TransferProvider'
import type { TransferStore } from './types'

let store!: TransferStore
function Grab() {
  const t = useTransfers()
  useEffect(() => {
    store = t.store
  }, [t.store])
  return null
}

afterEach(cleanup)

const leave = () => {
  const e = new Event('beforeunload', { cancelable: true })
  window.dispatchEvent(e)
  return e
}

const init = { kind: 'upload' as const, title: 'Uploading a.txt', node: 'node-a', destDir: '/d', itemsTotal: 1 }

describe('TransferProvider', () => {
  it('warns before the page closes while a transfer is running, and not after', () => {
    render(
      <TransferProvider>
        <Grab />
      </TransferProvider>,
    )
    expect(leave().defaultPrevented).toBe(false)
    const id = store.create(init, { cancel: () => undefined })
    expect(leave().defaultPrevented).toBe(true)
    store.finish(id, 'done')
    expect(leave().defaultPrevented).toBe(false)
  })

  it('stops warning once the provider is gone', () => {
    const view = render(
      <TransferProvider>
        <Grab />
      </TransferProvider>,
    )
    store.create(init, { cancel: () => undefined })
    view.unmount()
    expect(leave().defaultPrevented).toBe(false)
  })
})
