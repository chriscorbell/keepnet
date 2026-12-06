/**
 * Opens the file or folder picker of the toolbar's Upload button (its hidden inputs), for other
 * places that offer Upload, such as the folder's right-click menu. The inputs exist only while
 * the folder takes uploads, so this does nothing otherwise.
 */
export function pickUpload(kind: 'files' | 'folder'): void {
  document.querySelector<HTMLInputElement>(`[data-testid="upload-${kind}-input"]`)?.click()
}
