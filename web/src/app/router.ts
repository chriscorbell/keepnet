import { browseHref, decodePath } from '../api/urls'

export type Route =
  | { name: 'home' }
  | { name: 'browse'; node: string; path: string }
  | { name: 'admin' }
  | { name: 'starred' }
  | { name: 'storage' }
  | { name: 'recent' }
  | { name: 'trash' }
  | { name: 'audit' }
  | { name: 'notFound'; pathname: string }

function decode(s: string): string {
  try {
    return decodeURIComponent(s)
  } catch {
    return s
  }
}

/** Maps a URL pathname to a route. Never throws. */
export function parseRoute(pathname: string): Route {
  const trimmed = pathname.replace(/\/+$/, '')
  if (trimmed === '') return { name: 'home' }
  const parts = trimmed.split('/') // ['', 'n', 'node', ...]
  switch (parts[1]) {
    case 'n': {
      if (!parts[2]) return { name: 'notFound', pathname }
      return { name: 'browse', node: decode(parts[2]), path: decodePath(parts.slice(3).join('/')) }
    }
    case 'admin':
      return parts.length === 2 ? { name: 'admin' } : { name: 'notFound', pathname }
    case 'pinned': // The old name of Starred: old links and bookmarks still work.
      return parts.length === 2 ? { name: 'starred' } : { name: 'notFound', pathname }
    case 'starred':
    case 'storage':
    case 'recent':
    case 'trash':
    case 'audit':
      return parts.length === 2 ? { name: parts[1] } : { name: 'notFound', pathname }
    default:
      return { name: 'notFound', pathname }
  }
}

/** The URL for a route; the inverse of `parseRoute`. */
export function formatRoute(route: Route): string {
  switch (route.name) {
    case 'home':
      return '/'
    case 'browse':
      return browseHref(route.node, route.path)
    case 'admin':
      return '/admin'
    case 'starred':
      return '/starred'
    case 'storage':
      return '/storage'
    case 'recent':
      return '/recent'
    case 'trash':
      return '/trash'
    case 'audit':
      return '/audit'
    case 'notFound':
      return route.pathname
  }
}
