// Settings this client keeps in the browser (localStorage), because Exchange SE has no mailbox setting for them that
// exmail models yet: the message list density, conversation view, the ribbon layout and the People display order.
// (OWA keeps conversation view per folder in its view states, which exmail does not store; `owa.layout_options` is
// rewritten whole by OWA's SetLayoutSettings, so it cannot hold it either.) (Exchange keeps the
// latter in `OWA.ViewStateConfiguration` / `PeopleHubDisplayOption`, a configuration exmail's OWA does not store.)

import { useSyncExternalStore } from 'react';

export type Density = 'roomy' | 'cozy' | 'compact';
/** Message list text size (Settings > Mail > Message list). */
export type TextSize = 'small' | 'medium' | 'large';
export type NameOrder = 'firstLast' | 'lastFirst';
/** The ribbon of Mail: one row of commands (Outlook's default) or the Classic one with grouped large buttons. */
export type RibbonLayout = 'simplified' | 'classic';

export interface LocalPrefs {
  density: Density;
  textSize: TextSize;
  peopleOrder: NameOrder;
  /** Mail lists grouped by conversation (Outlook's default) or one row per message. */
  conversationView: boolean;
  ribbon: RibbonLayout;
  /** The folder pane starts open (Settings > Mail > Folder pane); a narrow window starts with it closed anyway. */
  folderPaneOpen: boolean;
  /** View > Message preview: the list rows show the preview text (365: "Show or hide preview text in the message list"). */
  messagePreview: boolean;
  /** Settings > Mail > Message List > Show deleted items: open conversations include Deleted Items (365's opt-in; off by default here). */
  showDeletedItems: boolean;
  /** Settings > General > Search > Search scope: where the search box looks first (365: "Search scope"). */
  searchScope: 'folder' | 'subfolders' | 'all';
  /** Settings > General > Search > Search history and suggestions: the search box lists recent searches. */
  recentSearches: boolean;
  /** Settings > Mail > Compose > Cut, copy, and paste: what a paste keeps, by where the clipboard came from (365 `Kgyfh`). */
  pasteFromEmail: PasteDefault;
  pasteFromApps: PasteDefault;
  pasteFromDocs: PasteDefault;
  /** Settings > Mail > Message handling > Action confirmations: the notice after an action (365 `cVntQc`, `aWhOTe`). */
  actionConfirmations: boolean;
  /** Settings > General > Accessibility > Adjust timing: notices stay until dismissed (365 `uBwagb`). */
  noticesStay: boolean;
  /** Settings > General > Accessibility > Keytips: Alt shows the ribbon tabs' keys (365 `xaDxcb`). */
  keytips: boolean;
  /** Settings > Mail > Folder pane > Sort folders: A to Z or the server's own order (365 `BBd9wb`, `lsgAoe`). */
  folderSort: 'alpha' | 'custom';
  /** Settings > Mail > Customize actions > Swipe: what a swipe on a touch screen does (365 `NEOmld`, `w7oCCe`). */
  swipeRight: SwipeAction;
  swipeLeft: SwipeAction;
  /** Settings > Mail > Compose > Reply or Reply all: what Reply in the reading pane does (365 `OptionsView` `m8`: `replyAllByDefault`). */
  replyAllDefault: boolean;
  /** Settings > Mail > Compose > Recipient separators: a comma separates recipients too (365 `EHGJpc`); off: only semicolons (`_CYEu`). */
  commaSeparators: boolean;
  /** Settings > Mail > Compose > Undo send: seconds a sent message waits before it is really sent (365 `kne2Ke`; 0 = no delay, 0 to 30 in steps of 5). */
  undoSendSeconds: number;
  /** Settings > Mail > Compose > Message format: a new message opens with the Bcc / From field shown (365 `gKDiPe`, `QwFQd`). */
  alwaysShowBcc: boolean;
  alwaysShowFrom: boolean;
  /** Compose > Auto format options (365 `DYxsib`): lists and replacements as you type. */
  autoBullets: boolean;
  autoNumbers: boolean;
  autoOrdinals: boolean;
  autoHyphens: boolean;
  autoFractions: boolean;
}

/** What a paste keeps: the source's formatting, the compose form's own, or the text only (365 `_A9TSb`, `$80Qsd`, `rz5QUc`). */
export type PasteDefault = 'source' | 'merge' | 'text';
export type SwipeAction = 'none' | 'delete' | 'archive' | 'flag' | 'read' | 'pin';

export const LOCAL_PREFS_KEY = 'exmail.webmail.prefs';
export const DEFAULT_LOCAL_PREFS: LocalPrefs = { density: 'roomy', textSize: 'medium', peopleOrder: 'firstLast', conversationView: true, ribbon: 'simplified', folderPaneOpen: true, messagePreview: true, showDeletedItems: false, searchScope: 'all', recentSearches: true, pasteFromEmail: 'source', pasteFromApps: 'source', pasteFromDocs: 'source', actionConfirmations: true, noticesStay: false, keytips: false, folderSort: 'alpha', swipeRight: 'read', swipeLeft: 'delete', replyAllDefault: false, commaSeparators: false, undoSendSeconds: 0, alwaysShowBcc: false, alwaysShowFrom: false, autoBullets: true, autoNumbers: true, autoOrdinals: true, autoHyphens: true, autoFractions: true };

export function readLocalPrefs(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): LocalPrefs {
  let raw: unknown = null;
  try {
    raw = JSON.parse(storage?.getItem(LOCAL_PREFS_KEY) ?? 'null');
  } catch {
    raw = null;
  }
  const o = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  return {
    density: o.density === 'cozy' || o.density === 'compact' || o.density === 'roomy' ? o.density : DEFAULT_LOCAL_PREFS.density,
    textSize: o.textSize === 'small' || o.textSize === 'large' || o.textSize === 'medium' ? o.textSize : DEFAULT_LOCAL_PREFS.textSize,
    peopleOrder: o.peopleOrder === 'lastFirst' || o.peopleOrder === 'firstLast' ? o.peopleOrder : DEFAULT_LOCAL_PREFS.peopleOrder,
    conversationView: typeof o.conversationView === 'boolean' ? o.conversationView : DEFAULT_LOCAL_PREFS.conversationView,
    ribbon: o.ribbon === 'classic' || o.ribbon === 'simplified' ? o.ribbon : DEFAULT_LOCAL_PREFS.ribbon,
    folderPaneOpen: typeof o.folderPaneOpen === 'boolean' ? o.folderPaneOpen : DEFAULT_LOCAL_PREFS.folderPaneOpen,
    messagePreview: typeof o.messagePreview === 'boolean' ? o.messagePreview : DEFAULT_LOCAL_PREFS.messagePreview,
    showDeletedItems: typeof o.showDeletedItems === 'boolean' ? o.showDeletedItems : DEFAULT_LOCAL_PREFS.showDeletedItems,
    searchScope: o.searchScope === 'folder' || o.searchScope === 'subfolders' || o.searchScope === 'all' ? o.searchScope : DEFAULT_LOCAL_PREFS.searchScope,
    recentSearches: typeof o.recentSearches === 'boolean' ? o.recentSearches : DEFAULT_LOCAL_PREFS.recentSearches,
    pasteFromEmail: pasteOf(o.pasteFromEmail, DEFAULT_LOCAL_PREFS.pasteFromEmail),
    pasteFromApps: pasteOf(o.pasteFromApps, DEFAULT_LOCAL_PREFS.pasteFromApps),
    pasteFromDocs: pasteOf(o.pasteFromDocs, DEFAULT_LOCAL_PREFS.pasteFromDocs),
    actionConfirmations: typeof o.actionConfirmations === 'boolean' ? o.actionConfirmations : DEFAULT_LOCAL_PREFS.actionConfirmations,
    noticesStay: typeof o.noticesStay === 'boolean' ? o.noticesStay : DEFAULT_LOCAL_PREFS.noticesStay,
    keytips: typeof o.keytips === 'boolean' ? o.keytips : DEFAULT_LOCAL_PREFS.keytips,
    folderSort: o.folderSort === 'custom' || o.folderSort === 'alpha' ? o.folderSort : DEFAULT_LOCAL_PREFS.folderSort,
    swipeRight: swipeOf(o.swipeRight, DEFAULT_LOCAL_PREFS.swipeRight),
    swipeLeft: swipeOf(o.swipeLeft, DEFAULT_LOCAL_PREFS.swipeLeft),
    replyAllDefault: typeof o.replyAllDefault === 'boolean' ? o.replyAllDefault : DEFAULT_LOCAL_PREFS.replyAllDefault,
    commaSeparators: typeof o.commaSeparators === 'boolean' ? o.commaSeparators : DEFAULT_LOCAL_PREFS.commaSeparators,
    alwaysShowBcc: typeof o.alwaysShowBcc === 'boolean' ? o.alwaysShowBcc : DEFAULT_LOCAL_PREFS.alwaysShowBcc,
    alwaysShowFrom: typeof o.alwaysShowFrom === 'boolean' ? o.alwaysShowFrom : DEFAULT_LOCAL_PREFS.alwaysShowFrom,
    autoBullets: typeof o.autoBullets === 'boolean' ? o.autoBullets : DEFAULT_LOCAL_PREFS.autoBullets,
    autoNumbers: typeof o.autoNumbers === 'boolean' ? o.autoNumbers : DEFAULT_LOCAL_PREFS.autoNumbers,
    autoOrdinals: typeof o.autoOrdinals === 'boolean' ? o.autoOrdinals : DEFAULT_LOCAL_PREFS.autoOrdinals,
    autoHyphens: typeof o.autoHyphens === 'boolean' ? o.autoHyphens : DEFAULT_LOCAL_PREFS.autoHyphens,
    autoFractions: typeof o.autoFractions === 'boolean' ? o.autoFractions : DEFAULT_LOCAL_PREFS.autoFractions,
    undoSendSeconds: typeof o.undoSendSeconds === 'number' && Number.isFinite(o.undoSendSeconds) ? Math.min(30, Math.max(0, Math.round(o.undoSendSeconds))) : DEFAULT_LOCAL_PREFS.undoSendSeconds,
  };
}

function pasteOf(v: unknown, d: PasteDefault): PasteDefault {
  return v === 'source' || v === 'merge' || v === 'text' ? v : d;
}

const SWIPES: SwipeAction[] = ['none', 'delete', 'archive', 'flag', 'read', 'pin'];
function swipeOf(v: unknown, d: SwipeAction): SwipeAction {
  return SWIPES.includes(v as SwipeAction) ? (v as SwipeAction) : d;
}

/**
 * How long a notice after an action stays (ms; 0 until dismissed), or null when it is not shown: the confirmation of a success
 * is off with "Action confirmations" off, an error always shows (365: `aWhOTe`, `uBwagb`).
 */
export function noticeDuration(text: string, prefs: Pick<LocalPrefs, 'actionConfirmations' | 'noticesStay'> = localPrefs()): number | null {
  const error = /couldn.t|can.t|failed|error/i.test(text);
  if (!error && !prefs.actionConfirmations) return null;
  return prefs.noticesStay ? 0 : 4000;
}

const listeners = new Set<() => void>();
let current: LocalPrefs | null = null;

export function localPrefs(): LocalPrefs {
  current ??= readLocalPrefs();
  return current;
}

export function saveLocalPrefs(patch: Partial<LocalPrefs>, storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): LocalPrefs {
  current = { ...localPrefs(), ...patch };
  try {
    storage?.setItem(LOCAL_PREFS_KEY, JSON.stringify(current));
  } catch {
    // Storage blocked: the choice lasts for this page only.
  }
  listeners.forEach((l) => l());
  return current;
}

function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => void listeners.delete(l);
}

export function useLocalPrefs(): LocalPrefs {
  return useSyncExternalStore(subscribe, localPrefs, localPrefs);
}

/** A contact's name in the People display order ("Last, First" when both parts are known). */
export function orderedName(c: { displayName: string; givenName?: string; surname?: string }, order: NameOrder): string {
  if (order === 'lastFirst' && c.givenName?.trim() && c.surname?.trim()) return `${c.surname.trim()}, ${c.givenName.trim()}`;
  return c.displayName;
}
