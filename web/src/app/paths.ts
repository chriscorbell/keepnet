/** Helpers for canonical wire paths (`/`, `/home/me`, `/C:/Users/me`). */

export function pathSegments(wirePath: string): string[] {
  return wirePath.split('/').filter(Boolean)
}

export function joinPath(parent: string, name: string): string {
  return parent === '/' ? `/${name}` : `${parent}/${name}`
}

export function parentPath(wirePath: string): string {
  const segments = pathSegments(wirePath)
  segments.pop()
  return '/' + segments.join('/')
}

export function baseName(wirePath: string): string {
  return pathSegments(wirePath).pop() ?? ''
}

/** Wire path of the first `count` segments. */
export function pathPrefix(wirePath: string, count: number): string {
  return '/' + pathSegments(wirePath).slice(0, count).join('/')
}
