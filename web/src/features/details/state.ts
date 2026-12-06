import { updatePrefs, usePrefs } from '../../app/prefs'

/** Whether the Details pane beside the folder view is open (kept in the owner's prefs on the hub). */
export function useDetailsOpen(): [boolean, (open: boolean) => void] {
  const open = usePrefs().details_open
  return [open, setDetailsOpen]
}

export function setDetailsOpen(open: boolean): void {
  updatePrefs({ details_open: open })
}
