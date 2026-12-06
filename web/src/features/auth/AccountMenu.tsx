import { LogOut, ShieldOff, User } from 'lucide-react'
import { Menu } from '../../ui/Menu'
import { useSession } from './session'

export function AccountMenu() {
  const { user, signOut, signOutAll } = useSession()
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
