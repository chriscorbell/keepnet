import { useId, useRef, useState, type FormEvent } from 'react'
import { describeError, isApiError } from '../../api/client'
import type { FileEntry } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import { createEmptyFile } from '../upload/createFile'
import { newFileName, newFileSelection } from './newFile'
import { validateName } from './newFolder'

interface Props {
  node: string
  /** Wire path of the folder the file goes into. */
  dir: string
  /** Every name in the folder (hidden ones too), to suggest a free name and to refuse a taken one. */
  existing: readonly string[]
  /** The file was made. */
  onCreated: (entry: FileEntry) => void
  onClose: () => void
}

/** Asks for a name (Untitled.txt, the stem selected) and makes the empty file. */
export default function NewFileDialog({ node, dir, existing, onCreated, onClose }: Props) {
  const [name, setName] = useState(() => newFileName(existing))
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const selected = useRef(false)
  const formId = useId()
  const errorId = useId()

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (busy) return
    const problem = validateName(name, existing, '')
    if (problem) {
      setError(problem)
      return
    }
    setBusy(true)
    setError(null)
    try {
      const made = await createEmptyFile(node, dir, name)
      onCreated(made)
      onClose()
    } catch (err) {
      setError(isApiError(err) && err.code === 'conflict' ? err.message : describeError(err))
      setBusy(false)
    }
  }

  // Once the request is out the file will exist: the dialog stays until it answers.
  const close = () => {
    if (!busy) onClose()
  }

  return (
    <Dialog
      title="New file"
      onClose={close}
      footer={
        <>
          <Button onClick={close} disabled={busy}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" form={formId} disabled={busy} data-testid="new-file-create">
            Create
          </Button>
        </>
      }
    >
      <form id={formId} className="name-form" onSubmit={(e) => void submit(e)}>
        <label className="name-label" htmlFor={`${formId}-name`}>
          Name
        </label>
        <input
          id={`${formId}-name`}
          data-autofocus
          data-testid="new-file-name"
          className="name-input"
          value={name}
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          aria-invalid={error !== null}
          aria-describedby={error ? errorId : undefined}
          onChange={(e) => {
            setName(e.target.value)
            setError(null)
          }}
          onFocus={(e) => {
            // Once, when the dialog opens: typing replaces "Untitled" and keeps ".txt".
            if (selected.current) return
            selected.current = true
            const [from, to] = newFileSelection(e.currentTarget.value)
            e.currentTarget.setSelectionRange(from, to)
          }}
        />
        {error && (
          <p id={errorId} className="name-error" role="alert" data-testid="new-file-error">
            {error}
          </p>
        )}
      </form>
    </Dialog>
  )
}
