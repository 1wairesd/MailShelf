import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { Account, AccountFilters, AccountStats, CreateAccountInput, ImportExportResult, RevealPasswordResult, UpdateAccountInput } from '../types'
import type { TagRule, CreateTagRuleInput, UpdateTagRuleInput, TagRuleRunResult, Group, CreateGroupInput, UpdateGroupInput } from '../../shared/types'

// ─── AppSettings (mirrored from src-tauri/src/models.rs) ─────────────────────
export interface AppSettings {
  updates: {
    checkOnStartup: boolean
    autoDownload: boolean
    checkIntervalHours: 0 | 1 | 4 | 24
    channel: 'stable' | 'beta'
  }
  appearance: {
    theme: 'dark' | 'light' | 'system'
  }
}

export interface UpdateCheckInfo {
  hasUpdate: boolean
  currentVersion: string
  latestVersion?: string
  releaseUrl?: string
  error?: string
}

// Same public shape as the Electron preload API — components keep working
// unchanged; only the transport changed (ipcRenderer.invoke → Tauri invoke).
declare global {
  interface Window {
    api: {
      window: {
        minimize: () => void
        maximize: () => void
        close: () => void
        isMaximized: () => Promise<boolean>
      }
      accounts: {
        getAll: (filters?: AccountFilters) => Promise<Account[]>
        getById: (id: string) => Promise<Account | null>
        revealPassword: (id: string) => Promise<RevealPasswordResult>
        duplicate: (id: string) => Promise<Account | null>
        create: (input: CreateAccountInput) => Promise<Account>
        update: (id: string, input: UpdateAccountInput) => Promise<Account | null>
        delete: (id: string) => Promise<boolean>
        bulkDelete: (ids: string[]) => Promise<number>
        bulkUpdateStatus: (ids: string[], status: string) => Promise<number>
        bulkUpdateTag: (ids: string[], tag: string, mode: 'add' | 'remove') => Promise<number>
        getStats: () => Promise<AccountStats>
        getTags: () => Promise<string[]>
        getTagCounts: () => Promise<Record<string, number>>
        getTagsAndCounts: () => Promise<{ allTags: string[]; tagCounts: Record<string, number> }>
      }
      tagRules: {
        getAll: () => Promise<TagRule[]>
        create: (input: CreateTagRuleInput) => Promise<TagRule>
        update: (id: string, input: UpdateTagRuleInput) => Promise<TagRule | null>
        delete: (id: string) => Promise<boolean>
        run: () => Promise<TagRuleRunResult[]>
        runForced: () => Promise<TagRuleRunResult[]>
        onApplied: (cb: (data: { results: TagRuleRunResult[]; totalAffected: number }) => void) => () => void
      }
      data: {
        export: () => Promise<ImportExportResult>
        exportCSV: () => Promise<ImportExportResult>
        import: () => Promise<ImportExportResult>
      }
      groups: {
        getAll: () => Promise<Group[]>
        getCounts: () => Promise<Record<string, number>>
        create: (input: CreateGroupInput) => Promise<Group>
        update: (id: string, input: UpdateGroupInput) => Promise<Group | null>
        delete: (id: string) => Promise<boolean>
        addAccounts: (groupId: string, accountIds: string[]) => Promise<number>
        removeAccounts: (groupId: string, accountIds: string[]) => Promise<number>
        moveAccounts: (groupId: string | null, accountIds: string[]) => Promise<number>
        getAccountGroups: (accountId: string) => Promise<string[]>
      }
      app: {
        checkForUpdates: () => Promise<UpdateCheckInfo>
        getVersion: () => Promise<string>
        openExternal: (url: string) => Promise<void>
        getCryptoStatus: () => Promise<string>
        onKeyUnreadable: (cb: () => void) => () => void
        onNoSecureStorage: (cb: () => void) => () => void
      }
      updater: {
        check: () => Promise<UpdateCheckInfo>
        install: () => void
        onUpdateAvailable: (cb: (info: { version: string; releaseNotes?: string }) => void) => () => void
        onUpdateNotAvailable: (cb: () => void) => () => void
        onDownloadProgress: (cb: (p: { percent: number; transferred: number; total: number; bytesPerSecond: number }) => void) => () => void
        onUpdateDownloaded: (cb: (info: { version: string }) => void) => () => void
        onError: (cb: (err: { message: string }) => void) => () => void
      }
      settings: {
        get: () => Promise<AppSettings>
        updateUpdates: (patch: Partial<AppSettings['updates']>) => Promise<AppSettings>
        updateAppearance: (patch: Partial<AppSettings['appearance']>) => Promise<AppSettings>
        applyUpdaterSettings: () => void
      }
    }
  }
}

// ─── Event subscription helper ────────────────────────────────────────────────

/**
 * Tauri's `listen` is async (returns Promise<UnlistenFn>) while the Electron
 * API handed back a synchronous unsubscribe function. This wrapper preserves
 * that contract: cleanup before the subscription lands simply cancels it.
 */
function subscribe<T>(event: string, cb: (payload: T) => void): () => void {
  let unlisten: UnlistenFn | null = null
  let cancelled = false
  void listen<T>(event, (e) => cb(e.payload)).then((fn) => {
    if (cancelled) fn()
    else unlisten = fn
  })
  return () => {
    cancelled = true
    unlisten?.()
  }
}

// ─── Implementation ───────────────────────────────────────────────────────────

const windowApi = {
  minimize: () => { void getCurrentWindow().minimize().catch(console.warn) },
  maximize: () => {
    void (async () => {
      const win = getCurrentWindow()
      try {
        if (await win.isMaximized()) await win.unmaximize()
        else await win.maximize()
      } catch (e) {
        console.warn(e)
      }
    })()
  },
  close: () => { void getCurrentWindow().close().catch(console.warn) },
  isMaximized: (): Promise<boolean> => getCurrentWindow().isMaximized().catch(() => false),
}

const impl: Window['api'] = {
  window: windowApi,

  accounts: {
    getAll: (filters) => invoke('accounts_get_all', { filters: filters ?? {} }),
    getById: (id) => invoke('accounts_get_by_id', { id }),
    revealPassword: (id) => invoke('accounts_reveal_password', { id }),
    duplicate: (id) => invoke('accounts_duplicate', { id }),
    create: (input) => invoke('accounts_create', { input }),
    update: (id, input) => invoke('accounts_update', { id, input }),
    delete: (id) => invoke('accounts_delete', { id }),
    bulkDelete: (ids) => invoke('accounts_bulk_delete', { ids }),
    bulkUpdateStatus: (ids, status) => invoke('accounts_bulk_update_status', { ids, status }),
    bulkUpdateTag: (ids, tag, mode) => invoke('accounts_bulk_update_tag', { ids, tag, mode }),
    getStats: () => invoke('accounts_get_stats'),
    getTags: () => invoke('accounts_get_tags'),
    getTagCounts: () => invoke('accounts_get_tag_counts'),
    getTagsAndCounts: () => invoke('accounts_get_tags_and_counts'),
  },

  tagRules: {
    getAll: () => invoke('tag_rules_get_all'),
    create: (input) => invoke('tag_rules_create', { input }),
    update: (id, input) => invoke('tag_rules_update', { id, input }),
    delete: (id) => invoke('tag_rules_delete', { id }),
    run: () => invoke('tag_rules_run'),
    runForced: () => invoke('tag_rules_run_forced'),
    onApplied: (cb) => subscribe('tagRules:applied', cb),
  },

  data: {
    export: () => invoke('data_export'),
    exportCSV: () => invoke('data_export_csv'),
    import: () => invoke('data_import'),
  },

  groups: {
    getAll: () => invoke('groups_get_all'),
    getCounts: () => invoke('groups_get_counts'),
    create: (input) => invoke('groups_create', { input }),
    update: (id, input) => invoke('groups_update', { id, input }),
    delete: (id) => invoke('groups_delete', { id }),
    addAccounts: (groupId, accountIds) => invoke('groups_add_accounts', { groupId, accountIds }),
    removeAccounts: (groupId, accountIds) => invoke('groups_remove_accounts', { groupId, accountIds }),
    moveAccounts: (groupId, accountIds) => invoke('groups_move_accounts', { groupId, accountIds }),
    getAccountGroups: (accountId) => invoke('groups_get_account_groups', { accountId }),
  },

  app: {
    checkForUpdates: () => invoke('app_check_for_updates'),
    getVersion: () => invoke('app_get_version'),
    openExternal: (url) => invoke('app_open_external', { url }),
    getCryptoStatus: () => invoke('app_get_crypto_status'),
    // Emitted by the backend when master.key exists but cannot be decrypted.
    // The key is never deleted or replaced — the user is warned instead.
    onKeyUnreadable: (cb) => subscribe('app:key-unreadable', cb),
    // Emitted when no OS secret storage exists and a fresh unprotected key
    // was deliberately refused (Linux without Secret Service, etc.).
    onNoSecureStorage: (cb) => subscribe('app:no-secure-storage', cb),
  },

  updater: {
    check: () => invoke('updater_check'),
    install: () => { void invoke('updater_install').catch(console.warn) },
    onUpdateAvailable: (cb) => subscribe('updater:update-available', cb),
    onUpdateNotAvailable: (cb) => subscribe('updater:update-not-available', cb),
    // The official Tauri updater drives a signed download+install: it emits
    // progress as bytes stream, then update-downloaded once the artifact's
    // minisign signature is verified. On Windows the app then relaunches into
    // the new installer automatically; on macOS/Linux the user relaunches.
    onDownloadProgress: (cb) => subscribe('updater:download-progress', cb),
    onUpdateDownloaded: (cb) => subscribe('updater:update-downloaded', cb),
    onError: (cb) => subscribe('updater:error', cb),
  },

  settings: {
    get: () => invoke('settings_get'),
    updateUpdates: (patch) => invoke('settings_update_updates', { patch }),
    updateAppearance: (patch) => invoke('settings_update_appearance', { patch }),
    // The Rust updater re-arms its periodic timer automatically when
    // checkIntervalHours changes — nothing to re-apply here.
    applyUpdaterSettings: () => {},
  },
}

// Expose on window so existing `window.api.*` call sites (App.tsx,
// SidebarFooter) keep working exactly as under Electron.
if (typeof window !== 'undefined') {
  window.api = impl
}

export const api: Window['api'] = impl