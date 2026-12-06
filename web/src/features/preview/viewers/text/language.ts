import { LanguageDescription } from '@codemirror/language'
import { languages } from '@codemirror/language-data'

/** Names that `language-data` doesn't know but that are plain enough to highlight. */
const EXTRA_FILENAMES: Record<string, string> = {
  '.bashrc': 'x.sh',
  '.zshrc': 'x.sh',
  '.profile': 'x.sh',
  '.bash_profile': 'x.sh',
  '.env': 'x.properties',
  '.gitconfig': 'x.ini',
  '.editorconfig': 'x.ini',
  '.npmrc': 'x.ini',
  'cargo.lock': 'x.toml',
  'pipfile': 'x.toml',
  'justfile': 'Makefile',
  'gemfile': 'x.rb',
  'rakefile': 'x.rb',
  'jenkinsfile': 'x.groovy',
}

/** Finds the CodeMirror language for a file name, or null for plain text. */
export function matchLanguage(fileName: string): LanguageDescription | null {
  const base = fileName.split('/').pop() ?? fileName
  const direct = LanguageDescription.matchFilename(languages, base)
  if (direct) return direct
  const alias = EXTRA_FILENAMES[base.toLowerCase()]
  return alias ? LanguageDescription.matchFilename(languages, alias) : null
}
