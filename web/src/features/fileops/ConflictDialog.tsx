import { useId, useState } from 'react'
import { formatDate, formatSize } from '../../app/format'
import { baseName } from '../../app/paths'
import type { EntryKind } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import type { ConflictChoice, ConflictInfo } from './conflictTypes'
import './fileops.css'

interface Props {
  info: ConflictInfo
  onChoose(choice: ConflictChoice): void
}

function Side({ label, name, kind, size, mtime }: { label: string; name: string; kind: EntryKind; size?: number; mtime?: number }) {
  return (
    <div className="conflict-side">
      <div className="conflict-side-label">{label}</div>
      <div className="conflict-side-name" title={name}>
        {name}
      </div>
      <div className="conflict-side-meta">
        {kind === 'dir' ? 'Folder' : size === undefined ? 'File' : formatSize(size)}
        {mtime !== undefined && <> · {formatDate(mtime)}</>}
      </div>
    </div>
  )
}

/** The three ways out of a name clash, plus Cancel. Replace sends the old one to the trash. */
export function ConflictDialog({ info, onChoose }: Props) {
  const checkId = useId()
  const [all, setAll] = useState(false)
  const folder = baseName(info.destDir) || info.node
  const apply = info.remaining > 0 && all
  const choose = (mode: 'replace' | 'keep_both' | 'skip') => onChoose({ mode, applyToAll: apply })
  const incomingKind = info.incoming.kind
  // Copying an item into its own folder: the clash is the item itself, and replacing it with
  // itself would only trash it, so the agent refuses.
  const isItself = info.incoming.path !== undefined && info.incoming.path === info.existing.path && (info.incoming.node ?? info.node) === info.node

  return (
    <Dialog
      title={`“${info.name}” already exists in ${folder}`}
      onClose={() => onChoose({ mode: 'cancel' })}
      footer={
        <>
          <Button onClick={() => onChoose({ mode: 'cancel' })}>Cancel</Button>
          <Button onClick={() => choose('skip')}>Skip</Button>
          {!isItself && <Button onClick={() => choose('replace')}>Replace</Button>}
          <Button variant="primary" onClick={() => choose('keep_both')} data-autofocus>
            Keep both
          </Button>
        </>
      }
    >
      <div className="conflict-compare">
        <Side
          label="Already there"
          name={info.existing.name}
          kind={info.existing.kind}
          size={info.existing.size}
          mtime={info.existing.mtime_ms}
        />
        <Side
          label={info.operation === 'upload' ? 'Uploading' : info.operation === 'move' ? 'Moving' : 'Copying'}
          name={info.incoming.name}
          kind={incomingKind}
          size={info.incoming.size}
          mtime={info.incoming.mtime_ms}
        />
      </div>
      <p className="conflict-help">
        {!isItself && (
          <>
            <strong>Replace</strong> puts the {info.existing.kind === 'dir' ? 'folder' : 'file'} that’s there in the trash first, so you
            can get it back.{' '}
          </>
        )}
        <strong>Keep both</strong> numbers the new name.
      </p>
      {info.remaining > 0 && (
        <label className="conflict-all" htmlFor={checkId}>
          <input id={checkId} type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} />
          {info.operation === 'upload'
            ? 'Do this for the rest of this upload'
            : `Do this for the ${info.remaining} other ${info.remaining === 1 ? 'conflict' : 'conflicts'}`}
        </label>
      )}
    </Dialog>
  )
}
