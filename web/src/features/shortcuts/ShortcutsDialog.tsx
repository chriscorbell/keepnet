import { Fragment } from 'react'
import { Dialog } from '../../ui/Dialog'
import { isApplePlatform, shortcutSections } from '../browser/shortcuts'
import './shortcuts.css'

/** Every keyboard shortcut, grouped, generated from the table the key handlers use. */
export default function ShortcutsDialog({ onClose }: { onClose: () => void }) {
  const apple = isApplePlatform()
  const sections = shortcutSections(apple)
  return (
    <Dialog title="Keyboard shortcuts" onClose={onClose}>
      <div className="shortcuts" data-testid="shortcuts-dialog">
        {sections.map((section) => (
          <section key={section.id} className="shortcuts-section" aria-labelledby={`shortcuts-${section.id}`} data-testid={`shortcuts-${section.id}`}>
            <h3 id={`shortcuts-${section.id}`}>{section.title}</h3>
            <ul>
              {section.rows.map((row) => (
                <li key={row.id} data-shortcut={row.id}>
                  <span className="shortcuts-what">{row.description}</span>
                  <span className="shortcuts-keys">
                    {row.keys.map((chips, i) => (
                      <Fragment key={i}>
                        {i > 0 && <span className="shortcuts-or">or</span>}
                        <span className="shortcuts-combo">
                          {chips.map((chip, j) => (
                            <kbd key={j}>{chip}</kbd>
                          ))}
                        </span>
                      </Fragment>
                    ))}
                  </span>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </Dialog>
  )
}
