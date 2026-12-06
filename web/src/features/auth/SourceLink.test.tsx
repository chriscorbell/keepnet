import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { isWebUrl, SourceLink } from './SourceLink'

afterEach(cleanup)

describe('SourceLink', () => {
  it('renders a safe external link next to the version for an https URL', () => {
    render(<SourceLink version="1.2.3" sourceUrl="https://git.example.org/you/keepnet" />)
    const link = screen.getByRole('link', { name: 'Source code' })
    expect(link.getAttribute('href')).toBe('https://git.example.org/you/keepnet')
    expect(link.getAttribute('target')).toBe('_blank')
    expect(link.getAttribute('rel')).toBe('noopener noreferrer')
    expect(screen.getByTestId('source-line').textContent).toContain('Keepnet v1.2.3')
  })

  it('accepts http URLs', () => {
    render(<SourceLink version="1.2.3" sourceUrl="http://hub.example.lan/src" />)
    expect(screen.getByRole('link', { name: 'Source code' })).toBeTruthy()
  })

  it('renders no link when the URL is unset', () => {
    render(<SourceLink version="1.2.3" />)
    expect(screen.queryByRole('link')).toBeNull()
    expect(screen.getByTestId('source-line').textContent).toBe('Keepnet v1.2.3')
  })

  it.each(['javascript:alert(1)', 'data:text/html,hi', '//git.example.org/x', 'git.example.org/x', ''])(
    'renders no link for %j',
    (url) => {
      render(<SourceLink version="1.2.3" sourceUrl={url} />)
      expect(screen.queryByRole('link')).toBeNull()
    },
  )

  it('renders nothing without a version or a link', () => {
    const { container } = render(<SourceLink />)
    expect(container.firstChild).toBeNull()
  })

  it('checks the scheme case-insensitively and only at the start', () => {
    expect(isWebUrl('HTTPS://git.example.org')).toBe(true)
    expect(isWebUrl('x https://git.example.org')).toBe(false)
    expect(isWebUrl(undefined)).toBe(false)
  })
})
