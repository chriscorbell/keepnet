import { describe, expect, it } from 'vitest'
import { highlightParts, queryTerms } from './ResultRow'

describe('highlightParts', () => {
  it('marks every term case-insensitively and keeps the original text', () => {
    expect(highlightParts('Q1 Report (final).txt', queryTerms('q1 report'))).toEqual([
      { text: 'Q1', match: true },
      { text: ' ', match: false },
      { text: 'Report', match: true },
      { text: ' (final).txt', match: false },
    ])
  })

  it('treats regex characters in the query literally', () => {
    expect(highlightParts('a.b (1)', queryTerms('(1) .'))).toEqual([
      { text: 'a', match: false },
      { text: '.', match: true },
      { text: 'b ', match: false },
      { text: '(1)', match: true },
    ])
  })

  it('returns the text untouched without terms', () => {
    expect(highlightParts('plain', [])).toEqual([{ text: 'plain', match: false }])
  })
})
