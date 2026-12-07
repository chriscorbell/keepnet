import { useEffect, useEffectEvent, useState } from 'react'
import { Ban, Upload } from 'lucide-react'
import { baseName } from '../../app/paths'
import { isFileDrag, resetFileHover, useFileDragOnTarget } from '../fileops/dnd'
import { useConflictResolver, useNotices } from '../fileops/FileOpsProvider'
import { useTransfers } from '../transfers/TransferProvider'
import { uploadDropped } from './dropFiles'
import './upload.css'

export interface UploadTarget {
  node: string
  dir: string
  /** Non-null: drops are refused with this reason. */
  disabledReason: string | null
}

/** Window-wide drop target for files and folders from the desktop. `null`: not on a folder. */
export function UploadDropZone({ target }: { target: UploadTarget | null }) {
  const { store } = useTransfers()
  const resolveConflict = useConflictResolver()
  const notices = useNotices()
  const [dragging, setDragging] = useState(false)
  // A folder, place or machine under the pointer takes the files itself and says so (highlight and chip):
  // the full-page card would only hide it.
  const overTarget = useFileDragOnTarget()

  const onDrop = useEffectEvent((e: DragEvent) => {
    if (!target || target.disabledReason !== null || !e.dataTransfer) return
    uploadDropped(e.dataTransfer, target, { store, resolveConflict, notices })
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
      resetFileHover()
    }
    // Entering and leaving are counted on every page, target or not: the drag is over when the count
    // is back to 0, and whatever a folder row or place was still showing for it goes with it (a
    // cancelled drag may never tell the row it left).
    const enter = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      depth++
      if (!hasTarget()) return
      e.preventDefault()
      setDragging(true)
    }
    const over = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      e.preventDefault() // Required for the drop to be allowed (and, when refused, to stop the browser opening the file).
      if (e.dataTransfer) e.dataTransfer.dropEffect = accepting() ? 'copy' : 'none'
    }
    const leave = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      depth = Math.max(0, depth - 1)
      if (depth === 0) reset()
    }
    const drop = (e: DragEvent) => {
      if (!isFileDrag(e.dataTransfer)) return
      e.preventDefault() // Never let the browser navigate to a dropped file.
      reset()
      onDrop(e)
    }
    // A drop a target takes (a folder row, a place) never reaches the listener below, but it still ends the drag.
    const settle = (e: DragEvent) => {
      if (isFileDrag(e.dataTransfer)) reset()
    }
    window.addEventListener('drop', settle, true)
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
      window.removeEventListener('drop', settle, true)
      window.removeEventListener('dragend', reset)
      reset()
    }
  }, [])

  if (!target || !dragging || overTarget) return null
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
