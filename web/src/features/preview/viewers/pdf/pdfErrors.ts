/** Human message for an error from pdf.js's `getDocument`. */
export function describePdfError(e: unknown): string {
  const err = e as { name?: string; message?: string; status?: number } | null
  switch (err?.name) {
    case 'PasswordException':
      return 'This PDF is password protected.'
    case 'InvalidPDFException':
      return "This file isn't a valid PDF (or is damaged)."
    case 'MissingPDFException':
      return "The PDF couldn't be found."
    case 'ResponseException':
    case 'UnexpectedResponseException':
      return err.status ? `The hub answered ${err.status}.` : 'The hub refused to send the PDF.'
    default:
      return err?.message || 'Something went wrong while opening the PDF.'
  }
}
