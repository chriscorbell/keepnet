import { useState, type FormEvent } from 'react'
import { ApiError, describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import { MIN_PASSWORD_LEN } from '../../proto/generated'
import type { SessionInfo } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { AuthCard } from './AuthCard'
import { COOKIE_DROPPED } from './messages'
import { SourceLink } from './SourceLink'

/** Returns a message when the form isn't valid yet, else null. */
export function validateSetup(username: string, password: string, confirm: string): string | null {
  const name = username.trim()
  if (name.length < 1 || name.length > 64) return 'Choose a username between 1 and 64 characters.'
  if (password.length < MIN_PASSWORD_LEN) return `Use a password with at least ${MIN_PASSWORD_LEN} characters.`
  if (password !== confirm) return "The passwords don't match."
  return null
}

export function SetupScreen({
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
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    const problem = validateSetup(username, password, confirm)
    if (problem) {
      setError(problem)
      return
    }
    setBusy(true)
    setError(null)
    try {
      await api.setup({ username: username.trim(), password })
      const info = await onDone()
      if (info && !info.user) setError(COOKIE_DROPPED)
    } catch (err) {
      if (err instanceof ApiError && err.code === 'already_set_up') {
        // Someone else created the owner first: recheck, which moves on to the login screen.
        await onDone()
      } else {
        setError(describeError(err))
      }
    } finally {
      setBusy(false)
    }
  }

  return (
    <AuthCard title="Welcome to Keepnet" subtitle="Create the owner account to get started.">
      <form onSubmit={submit} className="auth-form">
        <div className="field">
          <label htmlFor="setup-username">Username</label>
          <input
            id="setup-username"
            name="username"
            autoComplete="username"
            autoFocus
            required
            maxLength={64}
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </div>
        <div className="field">
          <label htmlFor="setup-password">Password</label>
          <input
            id="setup-password"
            name="password"
            type="password"
            autoComplete="new-password"
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
          <span className="hint">At least {MIN_PASSWORD_LEN} characters.</span>
        </div>
        <div className="field">
          <label htmlFor="setup-confirm">Confirm password</label>
          <input
            id="setup-confirm"
            name="confirm"
            type="password"
            autoComplete="new-password"
            required
            value={confirm}
            onChange={(e) => setConfirm(e.target.value)}
          />
        </div>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <Button type="submit" variant="primary" disabled={busy}>
          Create account
        </Button>
      </form>
      <SourceLink className="is-auth" version={version} sourceUrl={sourceUrl} />
    </AuthCard>
  )
}
