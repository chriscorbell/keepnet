import { Component, type ReactNode } from 'react'

/**
 * Around a lazily loaded dialog: if its code can't be loaded (an open tab after an upgrade asks for
 * a file the hub no longer has), `onError` runs and nothing renders, instead of the whole app going.
 */
export class LoadBoundary extends Component<{ onError: () => void; children: ReactNode }, { failed: boolean }> {
  state = { failed: false }
  static getDerivedStateFromError() {
    return { failed: true }
  }
  componentDidCatch() {
    this.props.onError()
  }
  render() {
    return this.state.failed ? null : this.props.children
  }
}
