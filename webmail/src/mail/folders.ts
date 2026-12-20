// Folder order and tree helpers of the folder pane.

import type { MailFolder } from '../api/types';
import { localPrefs } from '../settings/local';

/**
 * Outlook's relative order of the well-known folders (analysis/95-webmail.md §2.4: Inbox, Drafts, Sent Items, Deleted
 * Items, Junk Email, Notes, Archive, Conversation History, Search Folders). They come first; all others follow by name.
 * (Outlook can show a user folder above Inbox, i.e. a user-chosen order; ours stays well-known-first.)
 */
export const WELL_KNOWN_ORDER = ['inbox', 'drafts', 'sentitems', 'deleteditems', 'junkemail', 'notes', 'archive', 'conversationhistory', 'searchfolders'] as const;

/** The well-known folders that have a route of their own (`/mail/inbox`); the others are `/mail/folder/<id>`. */
export const ROUTED_FOLDERS = ['inbox', 'drafts', 'sentitems', 'deleteditems', 'junkemail', 'archive'] as const;

function rank(f: MailFolder): number {
  const i = (WELL_KNOWN_ORDER as readonly string[]).indexOf((f.wellKnownName ?? '').toLowerCase());
  return i < 0 ? WELL_KNOWN_ORDER.length : i;
}

const collator = new Intl.Collator(undefined, { sensitivity: 'base', numeric: true });

/** Well-known folders first in Outlook's order, then the rest by display name (a new array). Settings > Mail > Folder pane > Sort folders "custom order": the rest stay in the order the server lists them. */
export function sortFolders(folders: readonly MailFolder[], custom = localPrefs().folderSort === 'custom'): MailFolder[] {
  if (custom) return [...folders].sort((a, b) => rank(a) - rank(b));
  return [...folders].sort((a, b) => rank(a) - rank(b) || collator.compare(a.displayName, b.displayName) || a.id.localeCompare(b.id));
}

/** The route segment of a folder: its well-known name (`/mail/inbox`) or `folder/<id>`. */
export function folderPath(f: MailFolder): string {
  return f.wellKnownName && (ROUTED_FOLDERS as readonly string[]).includes(f.wellKnownName)
    ? `/${f.wellKnownName}`
    : `/folder/${encodeURIComponent(f.id)}`;
}

/** True when `f` is the folder a route names (a well-known name or an id). */
export function matchesRoute(f: MailFolder, route: { wellKnown?: string; id?: string }): boolean {
  if (route.id !== undefined) return f.id === route.id;
  return route.wellKnown !== undefined && (f.wellKnownName ?? '').toLowerCase() === route.wellKnown.toLowerCase();
}

/** What a folder's badge counts. */
export type CountMode = 'unread' | 'total';

/**
 * 365's default for a folder (owa.AppBoot.m.16955bf4.js, `ez`: Drafts, Junk Email, Outbox, Notes and Scheduled count
 * their total items, every other folder its unread items). Deleted Items therefore shows its unread count, as all
 * the others do.
 */
export function defaultCountMode(wellKnownName: string | null | undefined): CountMode {
  return ['drafts', 'junkemail', 'outbox', 'notes', 'scheduled'].includes((wellKnownName ?? '').toLowerCase()) ? 'total' : 'unread';
}

/**
 * The count a folder shows (365's `FolderNode.renderRightCharm`): in total mode the total when it is above 0, else
 * the unread count; null for none. A total is written in brackets, as Outlook does for Drafts.
 */
export function folderCount(f: MailFolder, mode?: CountMode): { text: string; label: string } | null {
  const total = (mode ?? defaultCountMode(f.wellKnownName)) === 'total' && f.totalItemCount > 0;
  const n = total ? f.totalItemCount : f.unreadItemCount;
  if (!n) return null;
  return total ? { text: `[${n}]`, label: `[${n}] items` } : { text: String(n), label: `${n} unread` };
}

/** The item count that heads a folder's context menu (365 mail.runtime: `KhxKXb`, `ZSUSwd`, `bFliNd`, `S6sUbe`). */
export function itemCountText(f: Pick<MailFolder, 'totalItemCount' | 'unreadItemCount'>): string {
  const n = f.totalItemCount;
  const base = `${n} ${n === 1 ? 'item' : 'items'}`;
  return f.unreadItemCount > 0 ? `${base} (${f.unreadItemCount} unread)` : base;
}

export const COUNT_MODES_KEY = 'exmail.webmail.folderCountModes';

/** The per-folder choices of "Change folder count" (365 keeps them in the mailbox's folder view state; here in
 * localStorage, keyed by `favoriteRef`-style folder refs). */
export function loadCountModes(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): Record<string, CountMode> {
  try {
    const v: unknown = JSON.parse(storage?.getItem(COUNT_MODES_KEY) ?? '{}');
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      return Object.fromEntries(Object.entries(v).filter(([k, m]) => k.length <= 200 && (m === 'unread' || m === 'total')).slice(0, 500)) as Record<string, CountMode>;
    }
  } catch {
    // Storage blocked or junk: the defaults.
  }
  return {};
}

export function saveCountModes(modes: Record<string, CountMode>, storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): void {
  try {
    storage?.setItem(COUNT_MODES_KEY, JSON.stringify(modes));
  } catch {
    // Storage blocked: the change lasts for this page only.
  }
}
