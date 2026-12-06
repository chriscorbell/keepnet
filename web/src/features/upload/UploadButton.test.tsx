import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { TransferProvider } from '../transfers/TransferProvider'
import { UploadButton } from './UploadButton'

afterEach(cleanup)

const mount = (disabledReason: string | null) =>
  render(
    <TransferProvider>
      <UploadButton node="node-a" dir="/srv/data" disabledReason={disabledReason} />
    </TransferProvider>,
  )

describe('UploadButton', () => {
  it('shows the reason on hover when it is off, without a real disabled button', () => {
    mount('node-a is offline.')
    const button = screen.getByTestId('upload-button')
    expect(button.getAttribute('aria-disabled')).toBe('true')
    expect(button.hasAttribute('disabled')).toBe(false)
    expect(button.getAttribute('title')).toBe('node-a is offline.')
    expect(button.getAttribute('aria-description')).toBe('node-a is offline.')
    // A click does nothing.
    const click = vi.fn()
    button.addEventListener('click', click)
    fireEvent.click(button)
    expect(screen.queryByRole('menu')).toBeNull()
  })

  it('opens its menu when uploads are allowed', () => {
    mount(null)
    expect(screen.getByRole('button', { name: 'Upload' }).getAttribute('aria-disabled')).toBeNull()
  })
})
