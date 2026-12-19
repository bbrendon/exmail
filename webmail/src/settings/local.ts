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
}

export const LOCAL_PREFS_KEY = 'exmail.webmail.prefs';
export const DEFAULT_LOCAL_PREFS: LocalPrefs = { density: 'roomy', textSize: 'medium', peopleOrder: 'firstLast', conversationView: true, ribbon: 'simplified', folderPaneOpen: true, messagePreview: true, showDeletedItems: false };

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
  };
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
