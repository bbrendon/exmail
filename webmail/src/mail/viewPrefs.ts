// The settings the mail view applies (analysis/95-webmail.md §7.4/§7.5): the reading pane position (Settings > Mail >
// Layout, stored in OWA's `GlobalReadingPanePosition`) and when an opened message is marked read (Settings > Mail >
// Message handling, OWA's `PreviewMarkAsReadBehavior` / `PreviewMarkAsReadDelaytime`), read from the server once per
// page and again after the Settings dialog or the ribbon changed them. Density and conversation view are kept in the
// browser (settings/local.ts).

import { useEffect, useState } from 'react';
import type { ApiClient } from '../api/client';
import { useApi } from '../api/context';
import { warmPage } from '../settings/pageCache';
import { SettingsApi, type AccessibilitySettings, type LayoutSettings, type MessageHandlingSettings, type MessageListSettings } from '../settings/api';

export type ReadingPanePosition = LayoutSettings['readingPanePosition'];

export interface MailViewPrefs {
  readingPane: ReadingPanePosition;
  /** Focused Inbox is on: the Inbox has its Focused and Other tabs. */
  focusedInbox: boolean;
  markAsRead: MessageHandlingSettings['markAsRead'];
  markAsReadDelaySeconds: number;
  readReceipts: MessageHandlingSettings['readReceipts'];
  /** Settings > General > Accessibility > Keyboard shortcuts: only `off` stops the mail shortcuts. */
  keyboardShortcuts: AccessibilitySettings['keyboardShortcuts'];
  /** Settings > Mail > Message list > Conversation order (OWA's `ConversationSortOrder`). */
  conversationSortOrder: MessageListSettings['conversationSortOrder'];
  /** Settings > Mail > Message handling > Message options: what opens after a message is moved or deleted. */
  afterMoveOrDelete: MessageHandlingSettings['afterMoveOrDelete'];
}

/** Exchange's defaults: the pane on the right, read when the selection moves on (`OnSelectionChange`). */
export const DEFAULT_VIEW_PREFS: MailViewPrefs = { readingPane: 'right', focusedInbox: true, markAsRead: 'onSelectionChange', markAsReadDelaySeconds: 5, readReceipts: 'ask', keyboardShortcuts: 'outlook', conversationSortOrder: 'newestOnTop', afterMoveOrDelete: 'next' };

let cache: { client: ApiClient; prefs: Promise<MailViewPrefs> } | null = null;
const listeners = new Set<() => void>();

export function loadMailViewPrefs(client: ApiClient): Promise<MailViewPrefs> {
  if (!cache || cache.client !== client) {
    const api = new SettingsApi(client);
    warmPage(api, 'calendar');
    const prefs = Promise.all([api.page('layout').catch(() => undefined), api.page('messageHandling').catch(() => undefined), api.page('accessibility').catch(() => undefined), api.page('messageList').catch(() => undefined)]).then(([layout, handling, access, list]) => ({
      readingPane: layout?.readingPanePosition ?? DEFAULT_VIEW_PREFS.readingPane,
      focusedInbox: layout?.focusedInbox ?? DEFAULT_VIEW_PREFS.focusedInbox,
      markAsRead: handling?.markAsRead ?? DEFAULT_VIEW_PREFS.markAsRead,
      markAsReadDelaySeconds: handling?.markAsReadDelaySeconds ?? DEFAULT_VIEW_PREFS.markAsReadDelaySeconds,
      readReceipts: handling?.readReceipts ?? DEFAULT_VIEW_PREFS.readReceipts,
      keyboardShortcuts: access?.keyboardShortcuts ?? DEFAULT_VIEW_PREFS.keyboardShortcuts,
      conversationSortOrder: list?.conversationSortOrder ?? DEFAULT_VIEW_PREFS.conversationSortOrder,
      afterMoveOrDelete: handling?.afterMoveOrDelete ?? DEFAULT_VIEW_PREFS.afterMoveOrDelete,
    }));
    cache = { client, prefs };
  }
  return cache.prefs;
}

/** After a settings change: the mail view reads them again. */
export function invalidateMailViewPrefs(): void {
  cache = null;
  listeners.forEach((l) => l());
}

/** The prefs, with `loaded` false (and the defaults) until the server answered. */
export function useMailViewPrefs(): MailViewPrefs & { loaded: boolean } {
  const client = useApi();
  const [prefs, setPrefs] = useState<MailViewPrefs & { loaded: boolean }>({ ...DEFAULT_VIEW_PREFS, loaded: false });
  const [version, setVersion] = useState(0);
  useEffect(() => {
    const l = () => setVersion((v) => v + 1);
    listeners.add(l);
    return () => void listeners.delete(l);
  }, []);
  useEffect(() => {
    let live = true;
    loadMailViewPrefs(client).then((p) => live && setPrefs({ ...p, loaded: true }));
    return () => {
      live = false;
    };
  }, [client, version]);
  return prefs;
}

/** Seconds after opening until a message is marked read: 0 at once, null never. "When the selection changes" marks it
 * as it opens, as Outlook on the web does. */
export function markReadDelay(p: Pick<MailViewPrefs, 'markAsRead' | 'markAsReadDelaySeconds'>): number | null {
  if (p.markAsRead === 'never') return null;
  if (p.markAsRead === 'delayed') return Math.max(0, Math.min(30, p.markAsReadDelaySeconds));
  return 0;
}
