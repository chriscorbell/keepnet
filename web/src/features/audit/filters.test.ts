import { describe, expect, it } from 'vitest'
import { actionLabel, buildQuery, GROUP_LABEL, NO_FILTERS, PAGE_SIZE, parseLocation } from './filters'

describe('buildQuery', () => {
  it('asks only for the page when nothing is filtered', () => {
    expect(buildQuery(NO_FILTERS)).toEqual({ limit: PAGE_SIZE })
  })

  it('maps each group to an action prefix', () => {
    expect(buildQuery({ ...NO_FILTERS, group: 'file' }).action).toBe('file.')
    expect(buildQuery({ ...NO_FILTERS, group: 'trash' }).action).toBe('trash.')
    expect(buildQuery({ ...NO_FILTERS, group: 'auth' }).action).toBe('auth.')
    expect(buildQuery({ ...NO_FILTERS, group: 'node' }).action).toBe('node.')
  })

  it('labels the trash group for what it matches: emptying and automatic purges, not file.trash', () => {
    expect(GROUP_LABEL.trash).toBe('Trash emptied')
    expect(GROUP_LABEL.file).toBe('File changes')
  })

  it('combines node, result, text and the cursor', () => {
    expect(buildQuery({ group: 'file', node: 'node-a', result: 'error', text: '  report  ' }, 42)).toEqual({
      limit: PAGE_SIZE,
      action: 'file.',
      node: 'node-a',
      result: 'error',
      q: 'report',
      before: 42,
    })
    expect(buildQuery({ ...NO_FILTERS, result: 'ok' }).result).toBe('ok')
    expect(buildQuery({ ...NO_FILTERS, text: '   ' }).q).toBeUndefined()
  })
})

describe('parseLocation / actionLabel', () => {
  it('splits node:/path targets and leaves other targets alone', () => {
    expect(parseLocation('node-a:/srv/data/a.txt')).toEqual({ node: 'node-a', path: '/srv/data/a.txt' })
    expect(parseLocation('node-a:/')).toEqual({ node: 'node-a', path: '/' })
    expect(parseLocation('owner')).toBeNull()
    expect(parseLocation('node-a')).toBeNull()
  })
  it('names known actions and keeps unknown ones', () => {
    expect(actionLabel('file.trash')).toBe('Moved to trash')
    expect(actionLabel('thing.new')).toBe('thing.new')
  })
})
