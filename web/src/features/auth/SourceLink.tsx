import { Code2 } from 'lucide-react'
import './source-link.css'

/** True for a URL the UI may link to: only plain web links, never `javascript:` or the like. */
export function isWebUrl(url: string | undefined): url is string {
  return url !== undefined && /^https?:\/\//i.test(url)
}

/**
 * A quiet "Keepnet v0.1.0 · Source code" line. Keepnet is AGPL-3.0, so anyone using the service
 * can find where the source lives. The link shows only when the hub reports a web URL; the version
 * shows on its own otherwise, and nothing shows when both are missing.
 */
export function SourceLink({ version, sourceUrl, className }: { version?: string; sourceUrl?: string; className?: string }) {
  const link = isWebUrl(sourceUrl) ? sourceUrl : null
  if (!version && !link) return null
  return (
    <p className={`source-line${className ? ` ${className}` : ''}`} data-testid="source-line">
      {version && <span className="source-version">Keepnet v{version}</span>}
      {version && link && (
        <span className="source-sep" aria-hidden="true">
          ·
        </span>
      )}
      {link && (
        <a className="source-link" href={link} target="_blank" rel="noopener noreferrer">
          <Code2 size={12} aria-hidden="true" />
          <span>Source code</span>
        </a>
      )}
    </p>
  )
}
