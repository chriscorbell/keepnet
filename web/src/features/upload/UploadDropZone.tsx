import { useEffect, useEffectEvent, useState } from 'react'
import { Ban, Upload } from 'lucide-react'
import { baseName } from '../../app/paths'
import { isInternalDrag } from '../fileops/dnd'
import { useConflictResolver, useNotices } from '../fileops/FileOpsProvider'
import { useTransfers } from '../transfers/TransferProvider'
import { startCollected } from './start'
import { gatherFromDataTransfer } from './traverse'
import './upload.css'

export interface UploadTarget {
  node: string
  dir: string
  /** Non-null: drops are refused with this reason. */
  disabledReason: string | null
}

/** A drag from outside the page that carries files (not Keepnet's own items, not selected text). */
function isFileDrag(dt: DataTransfer | null): boolean {
  return !!dt && Array.from(dt.types ?? []).includes('Files') && !isInternalDrag(dt)
}

/** Window-wide drop target for files and folders from the desktop. `null`: not on a folder. */
export function UploadDropZone({ target }: { target: UploadTarget | null }) {
  const { store } = useTransfers()
  const resolveConflict = useConflictResolver()
  const notices = useNotices()
  const [dragging, setDragging] = useState(false)

  const onDrop = useEffectEvent((e: DragEvent) => {
    if (!target || target.disabledReason !== null || !e.dataTransfer) return
    // Read every dropped item now: the browser empties the DataTransfer when this handler returns.
    const gathered = gatherFromDataTransfer(e.dataTransfer)
    const { node, dir } = target
    void gathered.then(
      (collected) => startCollected({ node, dir, collected, store, resolveConflict, notices }),
      () => notices.error("Couldn't read what was dropped. Try again, or use the Upload button."),
    )
  })

  // Whether a drop here would be accepted; read by the window listeners without re-adding them.
  const accepting = useEffectEvent(() => target !== null && target.disabledReason === null)
  const hasTarget = useEffectEvent(() => target !== null)

  // The listeners live on every page: a file dropped where nothing takes it must not make the
  // browser navigate to it (and leave the app).
  useEffect(() => {
    let depth = 0
    const reset = () => {
      depth = 0
      setDragging(false)
    }
    const enter = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer) || !hasTarget()) return
      e.preventDefault()
      depth++
      setDragging(true)
    }
    const over = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      e.preventDefault() // Required for the drop to be allowed (and, when refused, to stop the browser opening the file).
      if (e.dataTransfer) e.dataTransfer.dropEffect = accepting() ? 'copy' : 'none'
    }
    const leave = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer) || !hasTarget()) return
      depth = Math.max(0, depth - 1)
      if (depth === 0) setDragging(false)
    }
    const drop = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      e.preventDefault() // Never let the browser navigate to a dropped file.
      reset()
      onDrop(e)
    }
    window.addEventListener('dragenter', enter)
    window.addEventListener('dragover', over)
    window.addEventListener('dragleave', leave)
    window.addEventListener('drop', drop)
    window.addEventListener('dragend', reset)
    return () => {
      window.removeEventListener('dragenter', enter)
      window.removeEventListener('dragover', over)
      window.removeEventListener('dragleave', leave)
      window.removeEventListener('drop', drop)
      window.removeEventListener('dragend', reset)
      reset()
    }
  }, [])

  if (!target || !dragging) return null
  const refused = target.disabledReason !== null
  const folder = target.dir === '/' ? 'the top folder' : baseName(target.dir)
  return (
    <div className={`drop-overlay${refused ? ' is-refused' : ''}`} role="presentation" data-testid="drop-overlay">
      <div className="drop-card">
        {refused ? <Ban size={32} aria-hidden="true" /> : <Upload size={32} aria-hidden="true" />}
        <span>{refused ? target.disabledReason : `Drop to upload to ${folder} on ${target.node}`}</span>
      </div>
    </div>
  )
}
