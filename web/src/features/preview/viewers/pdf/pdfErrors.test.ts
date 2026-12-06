import { describe, expect, it } from 'vitest'
import { describePdfError } from './pdfErrors'

describe('describePdfError', () => {
  it('explains the usual failures', () => {
    expect(describePdfError({ name: 'PasswordException' })).toMatch(/password/i)
    expect(describePdfError({ name: 'InvalidPDFException' })).toMatch(/valid PDF/)
    expect(describePdfError({ name: 'MissingPDFException' })).toMatch(/found/)
    expect(describePdfError({ name: 'ResponseException', status: 501 })).toBe('The hub answered 501.')
  })
  it('falls back to the message', () => {
    expect(describePdfError(new Error('boom'))).toBe('boom')
    expect(describePdfError(null)).toMatch(/went wrong/)
  })
})
