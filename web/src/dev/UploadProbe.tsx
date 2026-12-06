import { useState, type DragEvent } from 'react'
import { describeError } from '../api/client'
import * as api from '../api/endpoints'
import { collectFromDataTransfer, collectFromFileList, type UploadItem } from '../features/upload/traverse'
import type { UploadProbeFile } from '../proto/generated'
import { useDocumentTitle } from '../ui/hooks'
import './dev.css'

type State =
  | { phase: 'idle' }
  | { phase: 'reading' }
  | { phase: 'uploading'; count: number }
  | { phase: 'done'; files: UploadProbeFile[] }
  | { phase: 'error'; message: string }

// Directory pickers aren't in React's input typings.
const folderAttrs = { webkitdirectory: '' } as Record<string, string>

/** Dev-only page: uploads a picked or dropped folder to a probe that discards the bytes. */
export default function UploadProbe() {
  useDocumentTitle('Upload probe — Keepnet')
  const [state, setState] = useState<State>({ phase: 'idle' })
  const [over, setOver] = useState(false)

  const send = async (items: UploadItem[]) => {
    if (items.length === 0) {
      setState({ phase: 'error', message: 'No files found in that selection.' })
      return
    }
    setState({ phase: 'uploading', count: items.length })
    const form = new FormData()
    for (const { relativePath, file } of items) {
      form.append('path', relativePath)
      form.append('file', file, file.name)
    }
    try {
      const res = await api.uploadProbe(form)
      setState({ phase: 'done', files: res.files })
    } catch (e) {
      setState({ phase: 'error', message: describeError(e) })
    }
  }

  const onDrop = (e: DragEvent) => {
    e.preventDefault()
    setOver(false)
    setState({ phase: 'reading' })
    // Starts reading the drop synchronously, before the event ends.
    collectFromDataTransfer(e.dataTransfer).then(send, (err: unknown) =>
      setState({ phase: 'error', message: describeError(err) }),
    )
  }

  return (
    <div className="page probe-page">
      <h1>Upload probe</h1>
      <p className="muted">
        Dev tool: pick or drop a folder. Its structure is sent to the hub, which reads the bytes, discards them and
        lists what arrived.
      </p>

      <div className="field">
        <label htmlFor="folder-input">Choose a folder</label>
        <input
          id="folder-input"
          type="file"
          multiple
          {...folderAttrs}
          data-testid="folder-input"
          onChange={(e) => {
            const items = collectFromFileList(e.target.files ?? [])
            e.target.value = ''
            void send(items)
          }}
        />
      </div>

      <div
        className={`drop-zone${over ? ' is-over' : ''}`}
        data-testid="drop-zone"
        onDragOver={(e) => {
          e.preventDefault()
          setOver(true)
        }}
        onDragLeave={() => setOver(false)}
        onDrop={onDrop}
      >
        Drop files or folders here
      </div>

      <p className="probe-status" role="status" data-testid="probe-status">
        {state.phase === 'reading' && 'Reading the dropped items…'}
        {state.phase === 'uploading' && `Uploading ${state.count} files…`}
        {state.phase === 'done' && `The hub received ${state.files.length} files.`}
        {state.phase === 'error' && state.message}
      </p>

      {state.phase === 'done' && (
        <ul className="probe-result" data-testid="probe-result">
          {state.files.map((f, i) => (
            <li key={`${i}:${f.relative_path}`} title={`${f.size} bytes`}>
              {f.relative_path}
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
