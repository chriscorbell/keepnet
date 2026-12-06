import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import { Folder } from 'lucide-react'
import { listDir } from '../../api/endpoints'
import { browseHref } from '../../api/urls'
import { navigate } from '../../app/location'
import type { FileEntry } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import { completionText, normalizeGoToPath, splitForCompletion, suggestFolders } from './goTo'

interface Props {
  node: string
  /** The folder on screen: the field starts with it, selected. */
  path: string
  /** The machine's home folder, for `~`. */
  home: string | null
  showHidden: boolean
  onClose: () => void
}

/** How long typing pauses before the parent folder is listed for suggestions. */
const LIST_DELAY_MS = 150

/** "Go to folder": a path field for this machine, with the subfolders of the folder being typed offered below. */
export default function GoToDialog({ node, path, home, showHidden, onClose }: Props) {
  const [value, setValue] = useState(path)
  /** Suggestions stay hidden until the person types or presses an arrow key. */
  const [touched, setTouched] = useState(false)
  const [active, setActive] = useState(-1)
  const [listing, setListing] = useState<{ parent: string; entries: readonly FileEntry[] } | null>(null)
  const cache = useRef(new Map<string, readonly FileEntry[]>())
  const input = useRef<HTMLInputElement>(null)
  const listId = useId()
  const optionId = (i: number) => `${listId}-${i}`

  const { parent, prefix } = splitForCompletion(value, home)

  // The folder being typed is listed (once per folder, a moment after typing pauses). A folder
  // that can't be listed (typo, no permission) simply offers nothing.
  useEffect(() => {
    const ac = new AbortController()
    const cached = cache.current.get(parent)
    const timer = window.setTimeout(
      () => {
        const done = (entries: readonly FileEntry[]) => {
          if (!ac.signal.aborted) setListing({ parent, entries })
        }
        if (cached) return done(cached)
        listDir(node, parent, ac.signal).then(
          (res) => {
            cache.current.set(parent, res.entries)
            done(res.entries)
          },
          () => done([]),
        )
      },
      cached ? 0 : LIST_DELAY_MS,
    )
    return () => {
      window.clearTimeout(timer)
      ac.abort()
    }
  }, [node, parent])

  const suggestions = useMemo(
    () => (touched && listing?.parent === parent ? suggestFolders(listing.entries, prefix, showHidden) : []),
    [touched, listing, parent, prefix, showHidden],
  )

  const accept = (entry: FileEntry) => {
    setValue(completionText(entry))
    setActive(-1)
    setTouched(true)
    input.current?.focus()
  }

  const go = () => {
    navigate(browseHref(node, normalizeGoToPath(value, home)))
    onClose()
  }

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    // Escape and the Tab trap belong to the dialog around the field.
    if (e.nativeEvent.isComposing || e.keyCode === 229) return
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      setTouched(true)
      if (suggestions.length === 0) return
      const step = e.key === 'ArrowDown' ? 1 : -1
      setActive((i) => (i === -1 ? (step === 1 ? 0 : suggestions.length - 1) : (i + step + suggestions.length) % suggestions.length))
    } else if (e.key === 'Tab' && !e.shiftKey && suggestions.length > 0) {
      e.preventDefault()
      accept(suggestions[Math.max(0, active)]!)
    } else if (e.key === 'Enter') {
      e.preventDefault()
      const picked = suggestions[active]
      if (picked) accept(picked)
      else go()
    }
  }

  return (
    <Dialog
      title="Go to folder"
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" onClick={go} data-testid="goto-go">
            Go
          </Button>
        </>
      }
    >
      <div className="name-form">
        <label className="name-label" htmlFor={`${listId}-input`}>
          Folder on {node}
        </label>
        <input
          ref={input}
          id={`${listId}-input`}
          data-autofocus
          data-testid="goto-input"
          className="name-input"
          role="combobox"
          aria-expanded={suggestions.length > 0}
          aria-controls={listId}
          aria-autocomplete="list"
          aria-activedescendant={active >= 0 && suggestions[active] ? optionId(active) : undefined}
          value={value}
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          onFocus={(e) => e.currentTarget.select()}
          onChange={(e) => {
            setValue(e.target.value)
            setTouched(true)
            setActive(-1)
          }}
          onKeyDown={onKeyDown}
        />
        <ul id={listId} role="listbox" aria-label="Folders" className="goto-list" hidden={suggestions.length === 0} data-testid="goto-suggestions">
          {suggestions.map((s, i) => (
            <li
              key={s.path}
              id={optionId(i)}
              role="option"
              aria-selected={i === active}
              className={`goto-option${i === active ? ' is-active' : ''}`}
              data-testid="goto-suggestion"
              // Keep focus in the field: a click completes the path, it doesn't move the caret away.
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => accept(s)}
            >
              <Folder size={16} aria-hidden="true" />
              <span>{s.name}</span>
            </li>
          ))}
        </ul>
      </div>
    </Dialog>
  )
}
