import { useRef } from 'react'
import { FileUp, FolderUp, Upload } from 'lucide-react'
import { Menu } from '../../ui/Menu'
import { useConflictResolver } from '../fileops/FileOpsProvider'
import { useTransfers } from '../transfers/TransferProvider'
import { collectFromFileList } from './traverse'
import { startUpload } from './uploader'
import './upload.css'

export interface UploadButtonProps {
  node: string
  /** Wire path of the folder uploads go into. */
  dir: string
  /** Non-null: the button is disabled and this says why. */
  disabledReason: string | null
}

/** Toolbar button with a small menu: pick files (or photos on a phone), or a whole folder. */
export function UploadButton({ node, dir, disabledReason }: UploadButtonProps) {
  const { store } = useTransfers()
  const resolveConflict = useConflictResolver()
  const filesInput = useRef<HTMLInputElement>(null)
  const folderInput = useRef<HTMLInputElement>(null)

  const onPicked = (input: HTMLInputElement) => {
    const items = collectFromFileList(Array.from(input.files ?? []))
    input.value = '' // Picking the same files again must fire change again.
    if (items.length > 0) startUpload({ node, dir, items, store, resolveConflict })
  }

  if (disabledReason !== null) {
    return (
      <button
        type="button"
        className="upload-trigger is-disabled"
        data-testid="upload-button"
        disabled
        title={disabledReason}
        aria-description={disabledReason}
      >
        <Upload size={16} aria-hidden="true" />
        Upload
      </button>
    )
  }

  return (
    <div className="upload-button" data-testid="upload-button">
      <Menu
        label="Upload"
        className="upload-menu"
        align="start"
        trigger={
          <>
            <Upload size={16} aria-hidden="true" />
            Upload
          </>
        }
        items={[
          { label: 'Files…', icon: <FileUp size={16} aria-hidden="true" />, onSelect: () => filesInput.current?.click() },
          { label: 'Folder…', icon: <FolderUp size={16} aria-hidden="true" />, onSelect: () => folderInput.current?.click() },
        ]}
      />
      <input
        ref={filesInput}
        type="file"
        multiple
        hidden
        data-testid="upload-files-input"
        aria-label="Choose files to upload"
        onChange={(e) => onPicked(e.currentTarget)}
      />
      <input
        ref={(el) => {
          folderInput.current = el
          el?.setAttribute('webkitdirectory', '')
        }}
        type="file"
        multiple
        hidden
        data-testid="upload-folder-input"
        aria-label="Choose a folder to upload"
        onChange={(e) => onPicked(e.currentTarget)}
      />
    </div>
  )
}
