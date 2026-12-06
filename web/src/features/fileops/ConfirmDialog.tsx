import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import './fileops.css'

export interface ConfirmQuestion {
  title: string
  body: string
  confirmLabel: string
  danger?: boolean
}

/** A yes/no question. The safe answer (Cancel) is the Escape and backdrop answer. */
export function ConfirmDialog({ question, onAnswer }: { question: ConfirmQuestion; onAnswer(yes: boolean): void }) {
  return (
    <Dialog
      title={question.title}
      onClose={() => onAnswer(false)}
      footer={
        <>
          <Button onClick={() => onAnswer(false)} data-autofocus={question.danger ? true : undefined}>
            Cancel
          </Button>
          <Button variant={question.danger ? 'danger' : 'primary'} onClick={() => onAnswer(true)} data-autofocus={question.danger ? undefined : true}>
            {question.confirmLabel}
          </Button>
        </>
      }
    >
      <p className="confirm-body">{question.body}</p>
    </Dialog>
  )
}
