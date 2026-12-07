import { Keyboard, LogOut, ShieldOff, User } from 'lucide-react'
import { usePhone } from '../../ui/hooks'
import { Menu, type MenuItem } from '../../ui/Menu'
import { openShortcutsHelp } from '../shortcuts/ShortcutsHelp'
import { useSession } from './session'

export function AccountMenu() {
  const { user, signOut, signOutAll } = useSession()
  // A phone has no keyboard to show shortcuts for.
  const phone = usePhone()
  const help: MenuItem[] = phone ? [] : [{ label: 'Keyboard shortcuts', icon: <Keyboard size={14} aria-hidden="true" />, onSelect: openShortcutsHelp }]
  return (
    <Menu
      label="Account menu"
      className="account-menu"
      placement="above"
      trigger={
        <>
          <User size={16} aria-hidden="true" />
          <span className="account-name">{user.username}</span>
        </>
      }
      items={[
        ...help,
        { label: 'Sign out', icon: <LogOut size={14} aria-hidden="true" />, onSelect: () => void signOut() },
        {
          label: 'Sign out everywhere',
          icon: <ShieldOff size={14} aria-hidden="true" />,
          onSelect: () => void signOutAll(),
          danger: true,
        },
      ]}
    />
  )
}
