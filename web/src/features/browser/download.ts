/** Starts a browser download of a URL, as if a download link had been clicked. */
export function triggerDownload(href: string, name = ''): void {
  const a = document.createElement('a')
  a.href = href
  a.download = name
  a.rel = 'noopener'
  a.style.display = 'none'
  document.body.appendChild(a)
  a.click()
  a.remove()
}
