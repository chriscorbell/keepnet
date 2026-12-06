import { describe, expect, it } from 'vitest'
import { canEdit } from './editable'
import { matchLanguage } from './language'

describe('matchLanguage', () => {
  it.each([
    ['main.rs', 'Rust'],
    ['app.py', 'Python'],
    ['index.ts', 'TypeScript'],
    ['Component.tsx', 'TSX'],
    ['data.json', 'JSON'],
    ['README.md', 'Markdown'],
    ['style.css', 'CSS'],
    ['page.html', 'HTML'],
    ['run.sh', 'Shell'],
    ['config.yaml', 'YAML'],
    ['Cargo.toml', 'TOML'],
    ['Dockerfile', 'Dockerfile'],
    ['query.sql', 'SQL'],
    ['/srv/data/src/lib.go', 'Go'],
  ])('%s → %s', (file, name) => {
    expect(matchLanguage(file)?.name).toBe(name)
  })

  it('knows a few dotfiles and extensionless build files', () => {
    expect(matchLanguage('.bashrc')).not.toBeNull()
    expect(matchLanguage('Gemfile')?.name).toBe('Ruby')
  })

  it('returns null for plain text and unknown types', () => {
    expect(matchLanguage('notes.txt')).toBeNull()
    expect(matchLanguage('LICENSE')).toBeNull()
    expect(matchLanguage('weird.zzzz')).toBeNull()
  })
})

describe('canEdit', () => {
  const ok = { hasSave: true, size: 100, maxBytes: 1000, fullyLoaded: true, isText: true }
  it('needs the M4 switch, a save handler, small size, full load and text', () => {
    expect(canEdit(ok)).toBe(false) // EDITING_ENABLED is off in M3
    expect(canEdit(ok, true)).toBe(true)
    expect(canEdit({ ...ok, hasSave: false }, true)).toBe(false)
    expect(canEdit({ ...ok, size: 1001 }, true)).toBe(false)
    expect(canEdit({ ...ok, fullyLoaded: false }, true)).toBe(false)
    expect(canEdit({ ...ok, isText: false }, true)).toBe(false)
  })
})
