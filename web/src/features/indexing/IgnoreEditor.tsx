import { RotateCcw, Save } from 'lucide-react'
import { useId, useState } from 'react'
import { describeError } from '../../api/client'
import type { IndexSettingsView } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import * as api from './api'

/** One pattern per line, without trailing blank lines. Blank lines and `#` comments inside stay. */
export function parsePatterns(text: string): string[] {
  const lines = text.split(/\r?\n/)
  while (lines.length > 0 && lines[lines.length - 1]!.trim() === '') lines.pop()
  return lines
}

const toText = (list: readonly string[]) => list.join('\n')
const isPattern = (line: string) => line.trim() !== '' && !line.trimStart().startsWith('#')

interface Props {
  settings: IndexSettingsView
  onSaved: (settings: IndexSettingsView) => void
}

export function IgnoreEditor({ settings, onSaved }: Props) {
  const id = useId()
  // `null` follows the hub's list. Once the user types, the draft is theirs: polls never touch it.
  const [draft, setDraft] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState<string | null>(null)
  const [confirmReset, setConfirmReset] = useState(false)

  const serverText = toText(settings.ignore)
  const text = draft ?? serverText
  const dirty = draft !== null && toText(parsePatterns(draft)) !== serverText
  const atDefaults = toText(settings.default_ignore) === serverText
  const patternCount = parsePatterns(text).filter(isPattern).length

  const save = async (list: string[]) => {
    setBusy(true)
    setError(null)
    setSaved(null)
    try {
      onSaved(await api.putIgnore(list))
      setDraft(null)
      setSaved('Saved. Online agents are rescanning; offline ones pick it up when they reconnect.')
      return true
    } catch (e) {
      setError(describeError(e))
      return false
    } finally {
      setBusy(false)
    }
  }

  const reset = async () => {
    await save([...settings.default_ignore])
    setConfirmReset(false)
  }

  return (
    <section className="admin-section" aria-labelledby={`${id}-heading`}>
      <h3 id={`${id}-heading`}>Ignore list</h3>
      <p className="muted small">
        Entries that match are left out of the index, so they don&rsquo;t show up in search. This affects indexing and
        search only: you can still browse an ignored folder.
      </p>
      <details className="index-help">
        <summary>Pattern syntax</summary>
        <ul>
          <li>One pattern per line. Blank lines and lines starting with <code>#</code> are skipped.</li>
          <li>
            A name without <code>/</code> matches that name anywhere: <code>node_modules/</code>, <code>*.tmp</code>,{' '}
            <code>.DS_Store</code>.
          </li>
          <li>
            A trailing <code>/</code> matches folders only.
          </li>
          <li>
            A leading <code>/</code> matches a full path on the node: <code>/srv/data/scratch</code>,{' '}
            <code>/C:/Windows/Temp</code>.
          </li>
          <li>
            A leading <code>~/</code> matches under the home folder of the agent&rsquo;s user:{' '}
            <code>~/Library/Caches</code>.
          </li>
          <li>
            <code>*</code> matches any run of characters within one path segment, <code>?</code> one character. There is
            no <code>**</code>.
          </li>
          <li>An ignored folder isn&rsquo;t descended into, so everything below it is ignored too.</li>
          <li>Matching ignores case on Windows and macOS nodes, and respects it elsewhere.</li>
        </ul>
      </details>

      <div className="field">
        <label htmlFor={`${id}-text`}>Ignore patterns, one per line</label>
        <textarea
          id={`${id}-text`}
          className="ignore-text"
          value={text}
          rows={Math.min(18, Math.max(8, parsePatterns(text).length + 1))}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          wrap="off"
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? `${id}-error` : undefined}
          onChange={(e) => {
            setDraft(e.target.value)
            setSaved(null)
          }}
        />
      </div>
      {error && (
        <p id={`${id}-error`} className="form-error" role="alert" data-testid="ignore-error">
          {error}
        </p>
      )}

      <div className="ignore-actions">
        <Button variant="primary" disabled={busy || !dirty} onClick={() => void save(parsePatterns(text))}>
          <Save size={15} aria-hidden="true" /> Save
        </Button>
        {dirty && (
          <Button
            variant="ghost"
            disabled={busy}
            onClick={() => {
              setDraft(null)
              setError(null)
            }}
          >
            Discard changes
          </Button>
        )}
        <Button variant="ghost" disabled={busy || (atDefaults && !dirty)} onClick={() => setConfirmReset(true)}>
          <RotateCcw size={15} aria-hidden="true" /> Reset to defaults
        </Button>
        <span className="muted small ignore-state" data-testid="ignore-state" aria-live="polite">
          {dirty ? <strong className="unsaved">Unsaved changes</strong> : (saved ?? '')}
          {!dirty && !saved && `${patternCount} ${patternCount === 1 ? 'pattern' : 'patterns'}`}
        </span>
      </div>

      {confirmReset && (
        <Dialog
          title="Reset the ignore list?"
          onClose={() => setConfirmReset(false)}
          footer={
            <>
              <Button onClick={() => setConfirmReset(false)}>Cancel</Button>
              <Button variant="danger" disabled={busy} onClick={() => void reset()} data-autofocus>
                Reset to defaults
              </Button>
            </>
          }
        >
          <p>
            This replaces your list with the {settings.default_ignore.length} default patterns
            {dirty ? ', and drops the changes you haven’t saved' : ''}. Every node rescans to match.
          </p>
        </Dialog>
      )}
    </section>
  )
}
