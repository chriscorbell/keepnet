import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { RenameInput } from './RenameInput'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

function mount() {
  const onCommit = vi.fn(async () => true)
  const onCancel = vi.fn()
  render(<RenameInput name="a.txt" isDir={false} error={null} onCommit={onCommit} onCancel={onCancel} />)
  const input = screen.getByLabelText('New name for a.txt') as HTMLInputElement
  fireEvent.change(input, { target: { value: 'b.txt' } })
  return { input, onCommit, onCancel }
}

describe('RenameInput', () => {
  it('Enter commits the typed name', () => {
    const { input, onCommit } = mount()
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(onCommit).toHaveBeenCalledWith('b.txt')
  })

  it('Escape cancels, and the blur that follows as the field goes away commits nothing', () => {
    const { input, onCommit, onCancel } = mount()
    fireEvent.keyDown(input, { key: 'Escape' })
    expect(onCancel).toHaveBeenCalledTimes(1)
    fireEvent.blur(input)
    expect(onCommit).not.toHaveBeenCalled()
  })

  it('leaving the field commits a changed name', () => {
    const { input, onCommit } = mount()
    fireEvent.blur(input)
    expect(onCommit).toHaveBeenCalledWith('b.txt')
  })

  it('does not commit when the window loses focus', () => {
    vi.spyOn(document, 'hasFocus').mockReturnValue(false)
    const { input, onCommit, onCancel } = mount()
    fireEvent.blur(input)
    expect(onCommit).not.toHaveBeenCalled()
    expect(onCancel).not.toHaveBeenCalled()
  })

  it('leaves Enter to the input method while composing text', () => {
    const { input, onCommit } = mount()
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true })
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 })
    expect(onCommit).not.toHaveBeenCalled()
  })
})
