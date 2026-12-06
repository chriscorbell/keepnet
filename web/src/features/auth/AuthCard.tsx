import { Layers } from 'lucide-react'
import type { ReactNode } from 'react'
import './auth.css'

export function AuthCard({ title, subtitle, children }: { title: string; subtitle: string; children: ReactNode }) {
  return (
    <main className="center-screen">
      <div className="auth-card">
        <div className="auth-brand">
          <Layers size={22} aria-hidden="true" />
          <span>Keepnet</span>
        </div>
        <h1>{title}</h1>
        <p className="auth-sub">{subtitle}</p>
        {children}
      </div>
    </main>
  )
}
