import { Plus } from 'lucide-react'
import { useState, type FormEvent } from 'react'
import { describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import type { JoinTokenResponse } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { CopyBlock } from '../../ui/CopyBlock'
import { useNow } from '../../ui/hooks'
import { useNodes } from '../nodes/nodes'
import { validateNodeName } from './nodeName'

export function JoinCommand({ token }: { token: JoinTokenResponse }) {
  const now = useNow(15_000)
  const left = Math.max(0, Math.round((token.expires_at_ms - now) / 60_000))
  const expires = new Date(token.expires_at_ms).toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
  return (
    <div className="join-result" data-testid="join-result">
      <CopyBlock text={token.join_command} label="Join command" />
      <p className="muted">
        {left > 0 ? `Expires at ${expires} (in ${left} min)` : 'This token has expired.'} and works once. It is shown
        only now.
      </p>
      <p>
        Run the command in a terminal on the machine you want to add, as the user whose files you want to see. Then start
        the agent with <code>keepnet-agent run</code>. The node appears in the sidebar as soon as it connects.
      </p>
    </div>
  )
}

export function JoinTokenPanel() {
  const { refresh } = useNodes()
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [token, setToken] = useState<JoinTokenResponse | null>(null)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    const trimmed = name.trim()
    const problem = trimmed ? validateNodeName(trimmed) : null
    if (problem) {
      setError(problem)
      return
    }
    setBusy(true)
    setError(null)
    try {
      setToken(await api.createJoinToken(trimmed ? { node_name: trimmed } : {}))
      refresh()
    } catch (err) {
      setError(describeError(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="admin-section" aria-labelledby="add-node-heading">
      <h2 id="add-node-heading">Add a node</h2>
      <p className="muted">
        Install the agent on a machine, then run the join command below on it. Leave the name empty to use the machine’s
        host name.
      </p>
      <form className="inline-form" onSubmit={submit}>
        <div className="field">
          <label htmlFor="join-name">Node name (optional)</label>
          <input
            id="join-name"
            value={name}
            placeholder="e.g. node-a"
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => setName(e.target.value)}
          />
        </div>
        <Button type="submit" variant="primary" disabled={busy}>
          <Plus size={16} aria-hidden="true" />
          Create join command
        </Button>
      </form>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {token && <JoinCommand token={token} />}
    </section>
  )
}
