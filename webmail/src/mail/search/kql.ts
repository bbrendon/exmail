// The client side of mail search (analysis/95-webmail.md §2.8): reading a query the way the server does (KQL-lite:
// free words and "phrases", from:, to:, subject:, hasattachments:, received ranges; crates/ex-webmail/src/search.rs)
// to know which words to highlight in the results, and the search's place in the URL.

export interface ParsedQuery {
  /** Free words and phrases (lower case; a phrase keeps its blanks). */
  terms: string[];
  from: string[];
  to: string[];
  subject: string[];
  hasAttachments?: boolean;
  /** `received...` filters as typed (the server reads the dates). */
  received: string[];
}

/** The longest query the server takes, in characters. */
export const MAX_QUERY = 255;

/** Blank-separated tokens; a quoted run (also after `key:`) stays one token with its quotes. */
export function tokenize(q: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quoted = false;
  for (const c of q) {
    if (c === '"') {
      quoted = !quoted;
      cur += c;
    } else if (/\s/.test(c) && !quoted) {
      if (cur) out.push(cur);
      cur = '';
    } else cur += c;
  }
  if (cur) out.push(cur);
  return out;
}

const unquote = (v: string) => v.replace(/^"|"$/g, '').trim();

/** The words a value stands for: a quoted value is one phrase, else its alphanumeric runs (as the server's matcher). */
function words(value: string): string[] {
  const v = value.trim();
  if (v.startsWith('"')) {
    const p = unquote(v).toLowerCase();
    return p ? [p] : [];
  }
  const w = v.includes(':') ? v.slice(v.lastIndexOf(':') + 1) : v;
  return w
    .toLowerCase()
    .split(/[^\p{L}\p{N}]+/u)
    .filter((x) => x && x !== 'and');
}

export function parseQuery(q: string): ParsedQuery {
  const r: ParsedQuery = { terms: [], from: [], to: [], subject: [], received: [] };
  for (const t of tokenize(q)) {
    const m = /^(from|to|subject|hasattachments?|isread|isflagged|ismentioned|received)(:|>=|<=|>|<|=)(.*)$/i.exec(t);
    const key = m?.[1].toLowerCase();
    const value = m?.[3] ?? '';
    if (m && key !== 'received' && m[2] === ':' && unquote(value)) {
      if (key === 'from') r.from.push(unquote(value));
      else if (key === 'to') r.to.push(unquote(value));
      else if (key === 'subject') r.subject.push(unquote(value));
      else if (key === 'isread' || key === 'isflagged' || key === 'ismentioned') {
        // Filters of the server (the Filters panel): no words to highlight.
      } else {
        const v = unquote(value).toLowerCase();
        if (v === 'yes' || v === 'true') r.hasAttachments = true;
        else if (v === 'no' || v === 'false') r.hasAttachments = false;
        else r.terms.push(...words(t));
      }
    } else if (m && key === 'received' && /^\d{4}-\d{2}-\d{2}$|^\d{1,2}\/\d{1,2}\/\d{4}$/.test(unquote(value))) {
      r.received.push(t);
    } else r.terms.push(...words(t));
  }
  return r;
}

/** The words to highlight in a result: the free text and every text field's words. */
export function highlightTerms(q: string): string[] {
  const p = parseQuery(q);
  const all = [...p.terms, ...[...p.from, ...p.to, ...p.subject].flatMap((v) => words(v.includes(' ') ? `"${v}"` : v))];
  return [...new Set(all)].sort((a, b) => b.length - a.length);
}

export interface Piece {
  text: string;
  hit: boolean;
}

const isWordChar = (c: string | undefined) => c !== undefined && /[\p{L}\p{N}]/u.test(c);

/**
 * `text` cut into pieces, the hits being where a term starts a word (as the server matches: a word matches the start
 * of a word; a phrase anywhere). Case-insensitive.
 */
export function splitHighlight(text: string, terms: readonly string[]): Piece[] {
  if (!text || terms.length === 0) return [{ text, hit: false }];
  const lower = text.toLowerCase();
  // Lower-casing can change lengths (rarely): then no highlighting rather than wrong offsets.
  if (lower.length !== text.length) return [{ text, hit: false }];
  const marks = new Array<boolean>(text.length).fill(false);
  for (const t of terms) {
    if (!t) continue;
    const phrase = /[^\p{L}\p{N}]/u.test(t);
    let i = lower.indexOf(t);
    while (i >= 0) {
      if (phrase || !isWordChar(lower[i - 1])) for (let k = i; k < i + t.length; k++) marks[k] = true;
      i = lower.indexOf(t, i + 1);
    }
  }
  const out: Piece[] = [];
  for (let i = 0; i < text.length; ) {
    let j = i;
    while (j < text.length && marks[j] === marks[i]) j++;
    out.push({ text: text.slice(i, j), hit: marks[i] });
    i = j;
  }
  return out;
}

/** 365 scope menu: Current mailbox (`all`: every folder), Current folder, Subfolders (the folder and the folders below). */
export type SearchScope = 'all' | 'folder' | 'subfolders';

export interface SearchState {
  query: string;
  scope: SearchScope;
}

/** The search in a location's query string (`?search=...&scope=folder`), or null. */
export function searchFromUrl(search: string): SearchState | null {
  const p = new URLSearchParams(search);
  const query = (p.get('search') ?? '').slice(0, MAX_QUERY).trim();
  if (!query) return null;
  return { query, scope: p.get('scope') === 'folder' ? 'folder' : p.get('scope') === 'subfolders' ? 'subfolders' : 'all' };
}

/** The query string of a search (empty for none). */
export function searchToUrl(s: SearchState | null): string {
  if (!s || !s.query.trim()) return '';
  const p = new URLSearchParams({ search: s.query.trim().slice(0, MAX_QUERY) });
  if (s.scope !== 'all') p.set('scope', s.scope);
  return `?${p.toString()}`;
}
