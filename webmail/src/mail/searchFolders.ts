// Search folders: Graph's mailSearchFolder (`/me/mailFolders/searchfolders/childFolders`) and the choices of the Add search
// folder dialog. 365 (new Outlook, Settings > Mail > Search folders, owa.AppBoot `SearchFoldersOption`; labels from
// owa.consolidated.mail.runtime: `tyFole` Add search folder, `lAc3de` Search folder name, `j4Dky` Select search folder type, types
// `JhGOab` Unread mail, `OM53nb` Flagged for follow-up, `SfWSPc` Mail either unread or flagged for follow-up, `p4UcAe` Important
// mail, `X8Wumb` Mail with attachments, `s7f_6c` Mail from specific people, `ET0Izd` Categorized mail, `NCPB9` Large mail,
// `ChOFod` Mail sent directly to me, `GUA9Yd` Mail from and to specific people, `$Pz82` Mail sent to public groups, `hoED3b` Old mail,
// `DKv2K` Mail with specific words, `TL2o_c` Pinned mail; groups `nWrdYc` Reading mail, `foGd4b` Mail from people and lists, `MA$Qsc`
// Organizing mail; fields `c0$duc` Add people, `d5bAqb` Add categories, `lga7dd` Size larger than (`LGcdW` KB), `elavvd` Show mail older
// than, `PhMBpe` Specific words to search for, `aRxW9d` Add keywords to include., `GW_nNe` Filter to specific folders (Optional)).
// The server (crates/ex-webmail/src/searchfolders.rs) accepts exactly the filterQuery texts [`buildQuery`] writes.

import type { ApiClient } from '../api/client';
import type { MailFolder } from '../api/types';

/** The search folder types of 365's New search folder form, in its groups and order. */
export type Kind = 'unread' | 'flagged' | 'unreadOrFlagged' | 'important' | 'toMe' | 'people' | 'fromTo' | 'groups' | 'categories' | 'attachments' | 'large' | 'old' | 'words' | 'pinned';

export const GROUPS: readonly { label: string; kinds: readonly { key: Kind; label: string }[] }[] = [
  {
    label: 'Reading mail',
    kinds: [
      { key: 'unread', label: 'Unread mail' },
      { key: 'flagged', label: 'Flagged for follow-up' },
      { key: 'unreadOrFlagged', label: 'Mail either unread or flagged for follow-up' },
      { key: 'important', label: 'Important mail' },
    ],
  },
  {
    label: 'Mail from people and lists',
    kinds: [
      { key: 'toMe', label: 'Mail sent directly to me' },
      { key: 'people', label: 'Mail from specific people' },
      { key: 'fromTo', label: 'Mail from and to specific people' },
      { key: 'groups', label: 'Mail sent to public groups' },
    ],
  },
  {
    label: 'Organizing mail',
    kinds: [
      { key: 'categories', label: 'Categorized mail' },
      { key: 'attachments', label: 'Mail with attachments' },
      { key: 'large', label: 'Large mail' },
      { key: 'old', label: 'Old mail' },
      { key: 'words', label: 'Mail with specific words' },
      { key: 'pinned', label: 'Pinned mail' },
    ],
  },
];

export const KINDS = GROUPS.flatMap((g) => g.kinds);

/** 365: "You can't add more than 10 categories to a search folder." (`$nC3te`). */
export const MAX_CATEGORIES = 10;
export const MAX_PEOPLE = 10;
export const MAX_WORDS = 10;
export const MAX_WORD = 256;
export const MAX_NAME = 256;
const KB = 1024;
/** The server takes sizes up to 2 GiB. */
export const MAX_LARGE_KB = 2_000_000;
export const DEFAULT_LARGE_KB = 100;
/** "Show mail older than" starts this many days before today (365's default). */
export const DEFAULT_OLD_DAYS = 70;
/** The whole mailbox: what a search folder without chosen folders searches (365). */
export const WHOLE_MAILBOX = 'msgfolderroot';

/** What the form edits. */
export interface Draft {
  name: string;
  kind: Kind | '';
  /** `people`, `fromTo`, `groups`: addresses. */
  people: string[];
  /** `categories`: category names. */
  categories: string[];
  /** `large`: kilobytes. */
  largeKb: number;
  /** `old`: a local day, `YYYY-MM-DD`. */
  olderThan: string;
  /** `words`: keywords separated by ";". */
  words: string;
  /** "Filter to specific folders": off searches the whole mailbox. */
  filterFolders: boolean;
  /** Folder ids chosen when `filterFolders`. */
  sources: string[];
  /** "Search subfolders". */
  nested: boolean;
}

/** A local day as `YYYY-MM-DD`. */
export function dayText(d: Date): string {
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/** The "Show mail older than" default: `DEFAULT_OLD_DAYS` days before `now`. */
export function defaultOlder(now = new Date()): string {
  return dayText(new Date(now.getFullYear(), now.getMonth(), now.getDate() - DEFAULT_OLD_DAYS));
}

export function newDraft(now = new Date()): Draft {
  return { name: '', kind: '', people: [], categories: [], largeKb: DEFAULT_LARGE_KB, olderThan: defaultOlder(now), words: '', filterFolders: false, sources: [], nested: true };
}

export interface SearchFolder {
  '@odata.type': string;
  id: string;
  displayName: string;
  parentFolderId: string | null;
  unreadItemCount: number;
  totalItemCount: number;
  isSupported: boolean;
  includeNestedFolders: boolean;
  sourceFolderIds: string[];
  filterQuery: string | null;
}


const q = (s: string) => `'${s.replace(/'/g, "''")}'`;
const UNREAD = 'isRead eq false';
const FLAGGED = "flag/flagStatus eq 'flagged'";
const FROM = (a: string) => `from/emailAddress/address eq ${q(a)}`;
const FROM_TO = (a: string) => `participants/any(p:p/emailAddress/address eq ${q(a)})`;
const GROUP = (a: string) => `recipients/any(r:r/emailAddress/address eq ${q(a)})`;
const WORD = (w: string) => `subjectOrBody contains ${q(w)}`;

/** Addresses typed as `a@b.c; d@e.f` (also comma or space separated), lower case, no duplicates. */
export function parsePeople(text: string): string[] {
  const out: string[] = [];
  for (const p of text.split(/[;,\s]+/)) {
    const a = p.trim().toLowerCase();
    if (a && !out.includes(a)) out.push(a);
  }
  return out;
}

/** Keywords of the "Specific words" box: separated by ";", trimmed, no repeats (ignoring case). */
export function parseWords(text: string): string[] {
  const out: string[] = [];
  for (const w of text.split(';')) {
    const t = w.trim();
    if (t && !out.some((x) => x.toLowerCase() === t.toLowerCase())) out.push(t);
  }
  return out;
}

/** The start of a local day as `YYYY-MM-DDTHH:MM:SSZ` (what the server reads), or null for text that is not a day. */
export function dayToInstant(day: string): string | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(day);
  if (!m) return null;
  const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  if (d.getFullYear() !== Number(m[1]) || d.getMonth() !== Number(m[2]) - 1 || d.getDate() !== Number(m[3])) return null;
  const t = d.getTime();
  return t >= 0 && t <= 4_102_444_800_000 ? new Date(t).toISOString().replace(/\.\d{3}Z$/, 'Z') : null;
}

const isAddress = (a: string) => /^[^@\s";,()]+@[^@\s";,()]+$/.test(a);

/** The problem with the field of a type (null: complete). `step 3`. */
export function fieldProblem(d: Draft): string | null {
  switch (d.kind) {
    case 'people':
    case 'fromTo':
    case 'groups':
      if (d.people.length === 0) return 'Add at least one person.';
      if (d.people.length > MAX_PEOPLE) return `You can't add more than ${MAX_PEOPLE} people to a search folder.`;
      if (d.people.some((a) => !isAddress(a))) return 'Enter email addresses.';
      return null;
    case 'categories':
      if (d.categories.length === 0) return 'Select at least one category.';
      if (d.categories.length > MAX_CATEGORIES) return "You can't add more than 10 categories to a search folder."; // $nC3te
      return null;
    case 'large':
      return Number.isInteger(d.largeKb) && d.largeKb >= 1 && d.largeKb <= MAX_LARGE_KB ? null : `Enter a size from 1 to ${MAX_LARGE_KB} KB.`;
    case 'old':
      return dayToInstant(d.olderThan) ? null : 'Enter a valid date.';
    case 'words': {
      const w = parseWords(d.words);
      if (w.length === 0) return 'Please enter words to search for in email subject and body.';
      if (w.length > MAX_WORDS) return `You can't add more than ${MAX_WORDS} keywords to a search folder.`;
      if (w.some((x) => x.length > MAX_WORD)) return `A keyword can have at most ${MAX_WORD} characters.`;
      return null;
    }
    default:
      return null;
  }
}

/** Does the type have a field of its own (step 3)? */
export function hasField(kind: Kind | ''): boolean {
  return ['people', 'fromTo', 'groups', 'categories', 'large', 'old', 'words'].includes(kind);
}

/** The first problem with a draft, in 365's words where it has them; null when it can be saved. */
export function problem(d: Draft): string | null {
  if (!d.name.trim()) return 'Please enter a search folder name'; // lRseod
  if (!d.kind) return 'Please select a search folder type'; // yHhWac
  const f = fieldProblem(d);
  if (f) return f;
  if (d.filterFolders && d.sources.length === 0) return 'Select a folder to search in.';
  return null;
}

/** The filterQuery of a draft (call [`problem`] first). */
export function buildQuery(d: Draft): string {
  switch (d.kind) {
    case 'unread':
      return UNREAD;
    case 'flagged':
      return FLAGGED;
    case 'unreadOrFlagged':
      return `(${UNREAD} or ${FLAGGED})`;
    case 'important':
      return "importance eq 'high'";
    case 'attachments':
      return 'hasAttachments eq true';
    case 'toMe':
      return 'isToMe eq true';
    case 'people':
      return group(d.people.map(FROM));
    case 'fromTo':
      return group(d.people.map(FROM_TO));
    case 'groups':
      return group(d.people.map(GROUP));
    case 'categories':
      return group(d.categories.map((c) => `categories/any(c:c eq ${q(c)})`));
    case 'large':
      return `size ge ${Math.round(d.largeKb * KB)}`;
    case 'old':
      return `receivedDateTime lt ${dayToInstant(d.olderThan) ?? ''}`;
    case 'words':
      return group(parseWords(d.words).map(WORD));
    case 'pinned':
      return 'isPinned eq true';
    default:
      return '';
  }
}

function group(terms: string[]): string {
  return terms.length === 1 ? terms[0] : `(${terms.join(' or ')})`;
}

const unq = (s: string) => s.replace(/''/g, "'");

type Parsed = Pick<Draft, 'kind' | 'people' | 'categories' | 'largeKb' | 'olderThan' | 'words'>;

/** The type and values a filterQuery is, or null when the form cannot show it (then the folder is not edited here). */
export function parseQuery(query: string | null): Parsed | null {
  if (!query) return null;
  const base = { people: [] as string[], categories: [] as string[], largeKb: DEFAULT_LARGE_KB, olderThan: defaultOlder(), words: '' };
  const exact: Record<string, Kind> = {
    [UNREAD]: 'unread',
    [FLAGGED]: 'flagged',
    [`(${UNREAD} or ${FLAGGED})`]: 'unreadOrFlagged',
    "importance eq 'high'": 'important',
    'hasAttachments eq true': 'attachments',
    'isToMe eq true': 'toMe',
    'isPinned eq true': 'pinned',
  };
  if (exact[query]) return { kind: exact[query], ...base };
  const large = /^size ge (\d{1,10})$/.exec(query);
  if (large) {
    const kb = Number(large[1]) / KB;
    return Number.isInteger(kb) && kb >= 1 && kb <= MAX_LARGE_KB ? { kind: 'large', ...base, largeKb: kb } : null;
  }
  const old = /^receivedDateTime lt (\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z)$/.exec(query);
  if (old) {
    const d = new Date(old[1]);
    return Number.isNaN(d.getTime()) ? null : { kind: 'old', ...base, olderThan: dayText(d) };
  }
  const inner = query.startsWith('(') && query.endsWith(')') ? query.slice(1, -1) : query;
  // Terms end in a quote or a parenthesis; a keyword holding " or " splits wrong and is then not editable (safe).
  const terms = inner.split(/(?<=['\)]) or (?=[a-zA-Z])/);
  const re = (prefix: string, suffix: string) => new RegExp(`^${prefix}'((?:[^']|'')*)'${suffix}$`);
  const from = re('from/emailAddress/address eq ', '');
  const fromTo = re('participants/any\\(p:p/emailAddress/address eq ', '\\)');
  const grp = re('recipients/any\\(r:r/emailAddress/address eq ', '\\)');
  const cat = re('categories/any\\(c:c eq ', '\\)');
  const word = re('subjectOrBody contains ', '');
  const all = (r: RegExp) => terms.map((t) => r.exec(t)).every(Boolean);
  const values = (r: RegExp) => terms.map((t) => unq(r.exec(t)![1]));
  if (all(from)) return { kind: 'people', ...base, people: values(from) };
  if (all(fromTo)) return { kind: 'fromTo', ...base, people: values(fromTo) };
  if (all(grp)) return { kind: 'groups', ...base, people: values(grp) };
  if (all(cat)) return { kind: 'categories', ...base, categories: values(cat) };
  if (all(word)) return { kind: 'words', ...base, words: values(word).join('; ') };
  return null;
}

/** The draft of an existing folder (null: not editable here). */
export function draftOf(f: SearchFolder): Draft | null {
  const p = f.isSupported ? parseQuery(f.filterQuery) : null;
  if (!p) return null;
  const whole = f.sourceFolderIds.length === 1 && f.sourceFolderIds[0] === WHOLE_MAILBOX;
  return { name: f.displayName, ...p, filterFolders: !whole, sources: whole ? [] : f.sourceFolderIds, nested: whole ? true : f.includeNestedFolders };
}

/** The body of a create or update request: without chosen folders the whole mailbox with its subfolders (365). */
export function bodyOf(d: Draft): Record<string, unknown> {
  const whole = !d.filterFolders;
  return {
    '@odata.type': '#microsoft.graph.mailSearchFolder',
    displayName: d.name.trim(),
    includeNestedFolders: whole ? true : d.nested,
    sourceFolderIds: whole ? [WHOLE_MAILBOX] : d.sources,
    filterQuery: buildQuery(d),
  };
}

/** "Searches Inbox and its subfolders" for the list under the name. */
export function describe(f: SearchFolder, names: ReadonlyMap<string, string>): string {
  const where = f.sourceFolderIds.map((id) => names.get(id) ?? '').filter(Boolean);
  const all = f.sourceFolderIds.some((id) => names.get(id) === 'Top of Information Store' || id === 'msgfolderroot');
  const list = all ? 'all folders' : where.join(', ') || 'no folders';
  return `Searches ${list}${f.includeNestedFolders && !all ? ' and their subfolders' : ''}`;
}

export function isSearchFolder(f: Pick<MailFolder, '@odata.type'>): boolean {
  return f['@odata.type'] === '#microsoft.graph.mailSearchFolder';
}

/** The `searchfolders` node of the folder list (Graph's well-known name). */
export function isSearchRoot(f: Pick<MailFolder, 'wellKnownName'>): boolean {
  return f.wellKnownName === 'searchfolders';
}

const BASE = '/me/mailFolders/searchfolders/childFolders';

export class SearchFolderApi {
  constructor(private readonly client: ApiClient) {}

  async list(): Promise<SearchFolder[]> {
    return (await this.client.request<{ value: SearchFolder[] }>(BASE)).value;
  }

  create(d: Draft): Promise<SearchFolder> {
    return this.client.request<SearchFolder>(BASE, { method: 'POST', body: bodyOf(d) });
  }

  update(id: string, d: Draft): Promise<SearchFolder> {
    return this.client.request<SearchFolder>(`${BASE}/${encodeURIComponent(id)}`, { method: 'PATCH', body: bodyOf(d) });
  }

  remove(id: string): Promise<void> {
    return this.client.request<void>(`${BASE}/${encodeURIComponent(id)}`, { method: 'DELETE' });
  }
}
