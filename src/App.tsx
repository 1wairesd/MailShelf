import { useEffect, useState } from 'react'
import { TitleBar } from './components/TitleBar'
import { Sidebar } from './components/sidebar-modules'
import { SearchBar } from './components/SearchBar'
import { AccountList } from './components/AccountList'
import { AccountDetail } from './components/AccountDetail'
import { AccountForm } from './components/AccountForm'
import { ConfirmDialog } from './components/ConfirmDialog'
import { BulkActionBar } from './components/bulk-action'
import { ShortcutsModal } from './components/ShortcutsModal'
import { TagRulesModal } from './components/TagRulesModal'
import { SettingsPage } from './components/SettingsPage'
import { CommandPalette } from './components/CommandPalette'
import { ToastProvider, useToast } from './components/ui/toast'
import { useAccountStore } from './store/accountStore'
import { useTagRulesStore } from './store/tagRulesStore'
import { useSettingsStore } from './store/settingsStore'
import { useGroupsStore } from './store/groupsStore'
import { useKeyboardShortcuts } from './hooks/useKeyboardShortcuts'
import { api } from './lib/api'

function AppContent() {
  const { loadAccounts, loadStats, loadTags, activeAccountId } = useAccountStore()
  const { setLastRunResults } = useTagRulesStore()
  const { loadSettings } = useSettingsStore()
  const { loadGroups, loadGroupCounts } = useGroupsStore()
  const { toast } = useToast()
  const [showShortcuts, setShowShortcuts] = useState(false)
  const [showTagRules, setShowTagRules] = useState(false)
  const [showSettings, setShowSettings] = useState(false)
  const [showPalette, setShowPalette] = useState(false)

  useKeyboardShortcuts(() => setShowShortcuts(true))

  // Ctrl+K / Cmd+K — command palette
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.code === 'KeyK') {
        e.preventDefault()
        setShowPalette(v => !v)
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  useEffect(() => {
    if (typeof window.api === 'undefined') {
      console.error(
        '[MailShelf] window.api is UNDEFINED.\n' +
        'The Tauri API bridge did not initialise — check that src/lib/api.ts\n' +
        'is imported before the app renders.'
      )
      return
    }
    loadSettings()
    loadAccounts()
    loadStats()
    loadTags()
    loadGroups()
    loadGroupCounts()
    const unsub = api.tagRules.onApplied(({ results, totalAffected }) => {
      setLastRunResults(results)
      loadAccounts()
      loadStats()
      if (totalAffected > 0) {
        toast(`Tag rules applied: ${totalAffected} account${totalAffected !== 1 ? 's' : ''} updated`, 'success')
      }
    })
    // The backend never deletes or regenerates an unreadable key — warn the
    // user so they can restore a backup instead of silently losing passwords.
    const unsubKey = api.app.onKeyUnreadable(() => {
      toast(
        'Encryption key unreadable — saved passwords cannot be decrypted. Nothing was deleted; restore a backup or re-enter passwords.',
        'error'
      )
    })
    // Backend refused to create an unprotected key (no Secret Service, etc.).
    // Explicit refusal beats a silent security downgrade.
    const unsubNoStore = api.app.onNoSecureStorage(() => {
      toast(
        'No secure key storage available — password saving is disabled. Set up a system keyring (GNOME Keyring / KWallet) or accept file-mode keys via MAILSHELF_ALLOW_INSECURE_KEY=1.',
        'error'
      )
    })
    return () => {
      unsub()
      unsubKey()
      unsubNoStore()
    }
    // Initial data load + event subscriptions run exactly once on mount; the
    // referenced store actions and toast are stable, so the empty dependency
    // array is intentional.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  return (
    <div className="flex flex-col h-screen bg-shelf-bg text-shelf-text overflow-hidden">
      <TitleBar />

      <div className="flex flex-1 overflow-hidden">
        <Sidebar
          onOpenTagRules={() => setShowTagRules(true)}
          onOpenSettings={() => setShowSettings(true)}
          onShowShortcuts={() => setShowShortcuts(true)}
        />

        {showSettings ? (
          <SettingsPage onClose={() => setShowSettings(false)} />
        ) : (
          <>
            <div className="flex flex-col flex-1 overflow-hidden min-w-0">
              <SearchBar />
              <BulkActionBar />
              <AccountList />
            </div>

            {activeAccountId && <AccountDetail />}
          </>
        )}
      </div>

      <AccountForm />
      <ConfirmDialog />
      <ShortcutsModal open={showShortcuts} onClose={() => setShowShortcuts(false)} />
      <TagRulesModal open={showTagRules} onClose={() => setShowTagRules(false)} />
      <CommandPalette
        open={showPalette}
        onClose={() => setShowPalette(false)}
        onOpenSettings={() => { setShowPalette(false); setShowSettings(true) }}
      />
    </div>
  )
}

export default function App() {
  return (
    <ToastProvider>
      <AppContent />
    </ToastProvider>
  )
}
