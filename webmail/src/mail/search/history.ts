// Recent searches (the "history" rows of the search suggestions, analysis/95-webmail.md §2.8), kept in localStorage
// per browser. Outlook keeps them in the mailbox; ours stay on the device.

export const HISTORY_KEY = 'exmail.webmail.searchHistory';
/** Rows kept (and shown). */
export const MAX_HISTORY = 10;

export function loadHistory(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): string[] {
  try {
    const v: unknown = JSON.parse(storage?.getItem(HISTORY_KEY) ?? '[]');
    if (!Array.isArray(v)) return [];
    return [...new Set(v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0 && x.length <= 255))].slice(0, MAX_HISTORY);
  } catch {
    return [];
  }
}

/** The history with `query` first (once, compared ignoring case), at most MAX_HISTORY entries. */
export function addToHistory(history: readonly string[], query: string): string[] {
  const q = query.trim();
  if (!q) return [...history];
  return [q, ...history.filter((h) => h.toLowerCase() !== q.toLowerCase())].slice(0, MAX_HISTORY);
}

export function saveHistory(history: readonly string[], storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): void {
  try {
    storage?.setItem(HISTORY_KEY, JSON.stringify(history.slice(0, MAX_HISTORY)));
  } catch {
    // Storage blocked: the history lasts for this page only.
  }
}

/** The history rows that fit what is typed: all when nothing is typed, else those containing it. */
export function matchingHistory(history: readonly string[], typed: string): string[] {
  const t = typed.trim().toLowerCase();
  return t ? history.filter((h) => h.toLowerCase().includes(t)) : [...history];
}
