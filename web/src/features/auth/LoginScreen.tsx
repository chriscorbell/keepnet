import { useState, type FormEvent } from 'react'
import { describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import type { SessionInfo } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { AuthCard } from './AuthCard'
import { COOKIE_DROPPED } from './messages'
import { SourceLink } from './SourceLink'

export function LoginScreen({
  onDone,
  version,
  sourceUrl,
}: {
  onDone: () => Promise<SessionInfo | null>
  version?: string
  sourceUrl?: string
}) {
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      await api.login({ username: username.trim(), password })
      const info = await onDone()
      if (info && !info.user) setError(COOKIE_DROPPED)
    } catch (err) {
      setError(describeError(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <AuthCard title="Sign in" subtitle="Enter your Keepnet account.">
      <form onSubmit={submit} className="auth-form">
        <div className="field">
          <label htmlFor="login-username">Username</label>
          <input
            id="login-username"
            name="username"
            autoComplete="username"
            autoFocus
            required
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </div>
        <div className="field">
          <label htmlFor="login-password">Password</label>
          <input
            id="login-password"
            name="password"
            type="password"
            autoComplete="current-password"
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </div>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <Button type="submit" variant="primary" disabled={busy}>
          Sign in
        </Button>
      </form>
      <SourceLink className="is-auth" version={version} sourceUrl={sourceUrl} />
    </AuthCard>
  )
}
