// The "Search filters" panel of the search box (365: filtersButtonId, strings "Search filters", "Date range start /
// end", "Has attachments", "Unread", "Flagged", "Mentions", "Keywords", "Apply", "Reset"). The panel edits a query:
// each field is a KQL-lite term the server reads (crates/ex-webmail/src/search.rs), so the query text stays the truth.

import { MAX_QUERY, tokenize } from './kql';

export interface SearchFilters {
  /** Free words (365: "Keywords"). */
  keywords: string;
  from: string;
  to: string;
  /** 365 Cc (server: `cc:`). */
  cc: string;
  subject: string;
  /** `YYYY-MM-DD` or ''. */
  start: string;
  end: string;
  hasAttachments: boolean;
  /** 365 Read status dropdown: Any, Read, Unread (`isread:yes|no`). */
  readStatus: ReadStatus;
  /** 365 Categories filter (`category:`): messages carrying every name. */
  categories: string[];
  flagged: boolean;
  mentioned: boolean;
}

export type ReadStatus = 'any' | 'read' | 'unread';

export const NO_FILTERS: SearchFilters = { keywords: '', from: '', to: '', cc: '', subject: '', start: '', end: '', hasAttachments: false, readStatus: 'any', categories: [], flagged: false, mentioned: false };

const DATE = /^\d{4}-\d{2}-\d{2}$/;

const clean = (v: string) => v.replace(/"/g, '').trim();
const quoted = (v: string) => (/\s/.test(v) ? `"${v}"` : v);

/** The query a set of filters stands for (cut to the longest query the server takes). */
export function filtersToQuery(f: SearchFilters): string {
  const t: string[] = [];
  const kw = f.keywords.trim();
  if (kw) t.push(kw);
  for (const [key, v] of [['from', f.from], ['to', f.to], ['cc', f.cc], ['subject', f.subject]] as const) {
    const c = clean(v);
    if (c) t.push(`${key}:${quoted(c)}`);
  }
  if (f.start.trim() && DATE.test(f.start.trim())) t.push(`received>=${f.start.trim()}`);
  if (f.end.trim() && DATE.test(f.end.trim())) t.push(`received<=${f.end.trim()}`);
  if (f.hasAttachments) t.push('hasattachments:yes');
  if (f.readStatus === 'unread') t.push('isread:no');
  if (f.readStatus === 'read') t.push('isread:yes');
  for (const c of f.categories) if (clean(c)) t.push(`category:${quoted(clean(c))}`);
  if (f.flagged) t.push('isflagged:yes');
  if (f.mentioned) t.push('ismentioned:yes');
  return t.join(' ').slice(0, MAX_QUERY).trim();
}

/** The filters a query holds; what is not a filter term stays in `keywords`. */
export function queryToFilters(q: string): SearchFilters {
  const f: SearchFilters = { ...NO_FILTERS, categories: [] };
  const free: string[] = [];
  const unq = (v: string) => v.replace(/^"|"$/g, '');
  for (const tok of tokenize(q)) {
    const m = /^(from|to|cc|subject|category|hasattachments?|isread|isflagged|ismentioned):(.+)$/i.exec(tok);
    const r = /^received(>=|<=)(\d{4}-\d{2}-\d{2})$/i.exec(tok);
    if (m) {
      const key = m[1].toLowerCase();
      const v = unq(m[2]);
      const yes = /^(yes|true)$/i.test(v);
      const no = /^(no|false)$/i.test(v);
      if (key === 'from') f.from = v;
      else if (key === 'to') f.to = v;
      else if (key === 'cc') f.cc = v;
      else if (key === 'subject') f.subject = v;
      else if (key === 'category') f.categories.push(v);
      else if (key.startsWith('hasattachment') && yes) f.hasAttachments = true;
      else if (key === 'isread' && (yes || no)) f.readStatus = yes ? 'read' : 'unread';
      else if (key === 'isflagged' && yes) f.flagged = true;
      else if (key === 'ismentioned' && yes) f.mentioned = true;
      else free.push(tok);
    } else if (r) {
      if (r[1] === '>=') f.start = r[2];
      else f.end = r[2];
    } else free.push(tok);
  }
  f.keywords = free.join(' ');
  return f;
}

/** How many filters besides the keywords are set (365: "n other filters applied"). */
export function filterCount(f: SearchFilters): number {
  return [f.from, f.to, f.cc, f.subject, f.start, f.end].filter((v) => v.trim()).length + [f.hasAttachments, f.readStatus !== 'any', f.flagged, f.mentioned].filter(Boolean).length + f.categories.length;
}
