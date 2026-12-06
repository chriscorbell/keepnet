import { Plus } from 'lucide-react'
import { useState } from 'react'
import { newMenuItems, NO_FOLDER_REASON } from './entryMenu'
import { EntryMenu } from './EntryMenu'
import { useFolderActionTarget, type FolderAction } from './folderActions'

const NEW_ACTIONS = new Set<string>(['newFolder', 'newFile', 'uploadFiles', 'uploadFolder'])

/**
 * The "+ New" button and its menu (New folder, New file, Upload files, Upload folder). It acts on
 * the folder on screen through `folderActions`; with no folder on screen (Home, Trash) or a folder
 * that can't be written to, the items are shown off with the reason. `sidebar` is the prominent
 * pill at the top of the sidebar, `toolbar` the button next to Upload in the folder's toolbar.
 */
export function NewButton({ variant }: { variant: 'sidebar' | 'toolbar' }) {
  const target = useFolderActionTarget()
  const [anchor, setAnchor] = useState<HTMLElement | null>(null)
  const reason = target ? target.writeReason : NO_FOLDER_REASON

  return (
    <>
      <button
        type="button"
        className={`new-btn is-${variant}`}
        data-testid={`new-button-${variant}`}
        aria-haspopup="menu"
        aria-expanded={anchor !== null}
        title={target ? `New in ${target.path === '/' ? target.node : target.path}` : 'New'}
        onClick={(e) => setAnchor(e.currentTarget)}
      >
        <Plus size={variant === 'sidebar' ? 20 : 16} strokeWidth={variant === 'sidebar' ? 2.25 : 2} aria-hidden="true" />
        <span>New</span>
      </button>
      {anchor && (
        <EntryMenu
          name="New"
          label="New"
          anchor={anchor}
          items={newMenuItems(reason)}
          onSelect={(action) => {
            if (NEW_ACTIONS.has(action)) target?.run(action as FolderAction)
          }}
          onClose={() => setAnchor(null)}
        />
      )}
    </>
  )
}
