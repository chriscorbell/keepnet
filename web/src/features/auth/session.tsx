import { createContext, use, useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { describeError, setSessionLostHandler } from '../../api/client'
import * as api from '../../api/endpoints'
import type { SessionInfo, UserInfo } from '../../proto/generated'
import { resetCapabilities } from '../preview/capabilities'
import { thumbQueue } from '../preview/thumbQueue'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { Spinner } from '../../ui/Spinner'
import { LoginScreen } from './LoginScreen'
import { SetupScreen } from './SetupScreen'
import { WifiOff } from 'lucide-react'

interface SessionValue {
  user: UserInfo
  devMode: boolean
  version: string
  /** Where the AGPL source lives, when the hub knows. Only ever an http(s) URL. */
  sourceUrl: string | undefined
  signOut: () => Promise<void>
  signOutAll: () => Promise<void>
}

const SessionContext = createContext<SessionValue | null>(null)

export function useSession(): SessionValue {
  const value = use(SessionContext)
  if (!value) throw new Error('useSession outside AuthGate')
  return value
}

type State = { status: 'loading' } | { status: 'error'; message: string } | { status: 'ready'; info: SessionInfo }

/**
 * Decides between the setup screen, the login screen and the app. The URL never changes
 * while a login screen shows, so signing in returns to the page you were on.
 */
export function AuthGate({ children }: { children: ReactNode }) {
  const [state, setState] = useState<State>({ status: 'loading' })
  const [attempt, setAttempt] = useState(0)

  useEffect(() => {
    const ac = new AbortController()
    api
      .getSession(ac.signal)
      .then((info) => setState({ status: 'ready', info }))
      .catch((e: unknown) => {
        if (!ac.signal.aborted) setState({ status: 'error', message: describeError(e) })
      })
    return () => ac.abort()
  }, [attempt])

  /** Re-reads the session. Resolves with it, or null when the hub couldn't be reached. */
  const recheck = useCallback(async (): Promise<SessionInfo | null> => {
    try {
      const info = await api.getSession()
      setState({ status: 'ready', info })
      return info
    } catch (e) {
      setState({ status: 'error', message: describeError(e) })
      return null
    }
  }, [])

  useEffect(() => {
    setSessionLostHandler(() => void recheck())
    return () => setSessionLostHandler(null)
  }, [recheck])

  const info = state.status === 'ready' ? state.info : null
  const user = info?.user ?? null
  const devMode = info?.dev_mode ?? false
  const version = info?.version ?? ''
  const sourceUrl = info?.source_url

  // Whenever the session ends (sign-out, sign-out everywhere, an expired or revoked session), drop
  // what it fetched: thumbnails are object URLs of that user's files, and the capabilities are
  // theirs to ask for again.
  const signedIn = user !== null
  useEffect(() => {
    if (signedIn) return
    thumbQueue.clear()
    resetCapabilities()
  }, [signedIn])

  const value = useMemo<SessionValue | null>(
    () =>
      user
        ? {
            user,
            devMode,
            version,
            sourceUrl,
            signOut: async () => {
              await api.logout().catch(() => undefined)
              await recheck()
            },
            signOutAll: async () => {
              await api.logoutAll().catch(() => undefined)
              await recheck()
            },
          }
        : null,
    [user, devMode, version, sourceUrl, recheck],
  )

  if (state.status === 'loading') {
    return (
      <div className="center-screen">
        <Spinner />
      </div>
    )
  }
  if (state.status === 'error') {
    return (
      <div className="center-screen">
        <EmptyState icon={WifiOff} title="Can't reach the hub" tone="error">
          <p>{state.message}</p>
          <Button
            variant="primary"
            onClick={() => {
              setState({ status: 'loading' })
              setAttempt((n) => n + 1)
            }}
          >
            Try again
          </Button>
        </EmptyState>
      </div>
    )
  }
  if (state.info.setup_required) return <SetupScreen onDone={recheck} version={version} sourceUrl={sourceUrl} />
  if (!value) return <LoginScreen onDone={recheck} version={version} sourceUrl={sourceUrl} />
  return <SessionContext value={value}>{children}</SessionContext>
}
