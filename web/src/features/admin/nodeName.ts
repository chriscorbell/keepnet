/** Mirrors the hub's node-name rule: 1-63 of a-z, 0-9 and `-`, not starting or ending with `-`. */
export function validateNodeName(name: string): string | null {
  if (name.length === 0) return 'Enter a name.'
  if (name.length > 63) return 'Use at most 63 characters.'
  if (!/^[a-z0-9-]+$/.test(name)) return 'Use only lowercase letters, digits and hyphens.'
  if (name.startsWith('-') || name.endsWith('-')) return 'A name can’t start or end with a hyphen.'
  return null
}
