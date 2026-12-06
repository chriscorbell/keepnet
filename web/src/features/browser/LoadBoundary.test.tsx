import { cleanup, render, screen } from '@testing-library/react'
import { lazy, Suspense } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { LoadBoundary } from './LoadBoundary'

afterEach(cleanup)

describe('LoadBoundary', () => {
  it('reports a chunk that fails to load and renders nothing in its place', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined)
    const Broken = lazy(() => Promise.reject(new Error('Failed to fetch dynamically imported module')))
    const onError = vi.fn()
    render(
      <div data-testid="app">
        <p>Still here</p>
        <LoadBoundary onError={onError}>
          <Suspense fallback={null}>
            <Broken />
          </Suspense>
        </LoadBoundary>
      </div>,
    )
    await vi.waitFor(() => expect(onError).toHaveBeenCalledTimes(1))
    expect(screen.getByText('Still here')).toBeTruthy()
    vi.restoreAllMocks()
  })
})
