import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { setSessionLostHandler } from '../../api/client'
import { AuthGate } from './session'

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

type Handler = (url: string, init?: RequestInit) => Response | Promise<Response>
function mockHub(handler: Handler) {
  const fn = vi.fn(async (url: string, init?: RequestInit) => handler(String(url), init))
  vi.stubGlobal('fetch', fn)
  return fn
}

const session = (over: Record<string, unknown> = {}) => ({
  setup_required: false,
  user: null,
  version: '0.1.0',
  dev_mode: false,
  ...over,
})

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  setSessionLostHandler(null)
})

describe('AuthGate', () => {
  it('shows the first-run screen when setup is required and validates before sending', async () => {
    const fetchMock = mockHub((url) => (url.endsWith('/session') ? json(200, session({ setup_required: true })) : json(500, {})))
    render(<AuthGate>app</AuthGate>)

    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: 'owner' } })
    fireEvent.change(screen.getByLabelText('Password', { exact: true }), { target: { value: 'short' } })
    fireEvent.change(screen.getByLabelText('Confirm password'), { target: { value: 'short' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect((await screen.findByRole('alert')).textContent).toMatch(/at least 10 characters/)

    fireEvent.change(screen.getByLabelText('Password', { exact: true }), { target: { value: 'long-enough-password' } })
    fireEvent.change(screen.getByLabelText('Confirm password'), { target: { value: 'different-password!' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect((await screen.findByRole('alert')).textContent).toMatch(/don't match/)
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(0)
  })

  it('creates the account with the CSRF header, then shows the app', async () => {
    let signedIn = false
    const fetchMock = mockHub((url, init) => {
      if (url.endsWith('/setup') && init?.method === 'POST') {
        signedIn = true
        return json(200, session({ user: { username: 'owner' } }))
      }
      return json(200, signedIn ? session({ user: { username: 'owner' } }) : session({ setup_required: true }))
    })
    render(<AuthGate>the app</AuthGate>)
    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: ' owner ' } })
    fireEvent.change(screen.getByLabelText('Password', { exact: true }), { target: { value: 'long-enough-password' } })
    fireEvent.change(screen.getByLabelText('Confirm password'), { target: { value: 'long-enough-password' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await screen.findByText('the app')

    const post = fetchMock.mock.calls.find(([, init]) => init?.method === 'POST')!
    expect(JSON.parse(post[1]!.body as string)).toEqual({ username: 'owner', password: 'long-enough-password' })
    expect((post[1]!.headers as Record<string, string>)['x-keepnet-csrf']).toBe('1')
  })

  it('shows the login screen, reports bad credentials, and signs in', async () => {
    let ok = false
    mockHub((url, init) => {
      if (url.endsWith('/login') && init?.method === 'POST') {
        const body = JSON.parse(init.body as string) as { password: string }
        if (body.password === 'right-password') {
          ok = true
          return json(200, session({ user: { username: 'owner' } }))
        }
        return json(401, { error: { code: 'unauthorized', message: 'Wrong username or password.' } })
      }
      return json(200, ok ? session({ user: { username: 'owner' } }) : session())
    })
    render(<AuthGate>the app</AuthGate>)

    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: 'owner' } })
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'wrong' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect((await screen.findByRole('alert')).textContent).toBe('Wrong username or password.')

    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'right-password' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    await screen.findByText('the app')
  })

  it('goes back to the login screen when a later request says the session ended', async () => {
    let signedIn = true
    mockHub(() => json(200, signedIn ? session({ user: { username: 'owner' } }) : session()))
    render(<AuthGate>the app</AuthGate>)
    await screen.findByText('the app')

    signedIn = false
    const { request } = await import('../../api/client')
    mockHub((url) =>
      url.endsWith('/session')
        ? json(200, session())
        : json(401, { error: { code: 'unauthorized', message: 'Sign in required.' } }),
    )
    await request('/api/v1/nodes').catch(() => undefined)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Sign in' })).toBeTruthy())
  })

  it('re-enables the form and explains when the session cookie was not kept', async () => {
    mockHub((url, init) =>
      url.endsWith('/login') && init?.method === 'POST' ? json(200, session()) : json(200, session()),
    )
    render(<AuthGate>the app</AuthGate>)
    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: 'owner' } })
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'right-password' } })
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }))
    expect((await screen.findByRole('alert')).textContent).toBe(
      "Signed in, but the browser didn't keep the session cookie. Keepnet needs HTTPS (or localhost).",
    )
    await waitFor(() => expect((screen.getByRole('button', { name: 'Sign in' }) as HTMLButtonElement).disabled).toBe(false))
  })

  it('moves to the login screen when setup says the hub is already set up', async () => {
    let setUp = false
    mockHub((url, init) => {
      if (url.endsWith('/setup') && init?.method === 'POST') {
        setUp = true
        return json(409, { error: { code: 'already_set_up', message: 'Already set up.' } })
      }
      return json(200, setUp ? session() : session({ setup_required: true }))
    })
    render(<AuthGate>the app</AuthGate>)
    fireEvent.change(await screen.findByLabelText('Username'), { target: { value: 'owner' } })
    fireEvent.change(screen.getByLabelText('Password', { exact: true }), { target: { value: 'long-enough-password' } })
    fireEvent.change(screen.getByLabelText('Confirm password'), { target: { value: 'long-enough-password' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Sign in' })).toBeTruthy())
  })

  it('offers a retry when the hub is unreachable', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('offline')))
    render(<AuthGate>app</AuthGate>)
    expect(await screen.findByText("Can't reach the hub")).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy()
  })
})
