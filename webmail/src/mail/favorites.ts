// The Favorites section of the folder pane: the user's pinned folders, kept in localStorage (Outlook keeps them in
// the mailbox; the default set is Inbox, Sent Items and Drafts, analysis/95-webmail.md §2.4).

import type { MailFolder } from '../api/types';

export const FAVORITES_KEY = 'exmail.webmail.favorites';

/** A favourite is named by the folder's well-known name, else its id. */
export const DEFAULT_FAVORITES: readonly string[] = ['inbox', 'sentitems', 'drafts'];

/** At most this many favourites are kept (the stored value is client input too). */
const MAX = 50;

export function favoriteRef(f: Pick<MailFolder, 'id' | 'wellKnownName'>): string {
  return f.wellKnownName ? f.wellKnownName.toLowerCase() : f.id;
}

export function loadFavorites(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): string[] {
  let raw: string | null = null;
  try {
    raw = storage?.getItem(FAVORITES_KEY) ?? null;
  } catch {
    // Storage blocked: the default set.
  }
  if (raw === null) return [...DEFAULT_FAVORITES];
  try {
    const v: unknown = JSON.parse(raw);
    if (Array.isArray(v)) return [...new Set(v.filter((x): x is string => typeof x === 'string' && x.length > 0 && x.length <= 200))].slice(0, MAX);
  } catch {
    // Junk: the default set.
  }
  return [...DEFAULT_FAVORITES];
}

export function saveFavorites(refs: readonly string[], storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): void {
  try {
    storage?.setItem(FAVORITES_KEY, JSON.stringify(refs.slice(0, MAX)));
  } catch {
    // Storage blocked: the change lasts for this page only.
  }
}

/** The list with `ref` added at the end, or removed when it is there. */
export function toggleFavorite(refs: readonly string[], ref: string): string[] {
  return refs.includes(ref) ? refs.filter((r) => r !== ref) : [...refs, ref].slice(0, MAX);
}

/** The favourite folders, in the user's order, among the folders known so far (unknown ones are left out). */
export function favoriteFolders(refs: readonly string[], folders: readonly MailFolder[]): MailFolder[] {
  return refs.flatMap((r) => {
    const f = folders.find((x) => favoriteRef(x) === r);
    return f ? [f] : [];
  });
}

/** The list with `ref` one place up or down ("Move up" / "Move down" of a favourite's menu); unchanged at the ends. */
export function moveFavorite(refs: readonly string[], ref: string, dir: 'up' | 'down'): string[] {
  const i = refs.indexOf(ref);
  const j = dir === 'up' ? i - 1 : i + 1;
  if (i < 0 || j < 0 || j >= refs.length) return [...refs];
  const next = [...refs];
  [next[i], next[j]] = [next[j], next[i]];
  return next;
}
