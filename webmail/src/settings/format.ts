// Pure helpers of the settings pages: the sample of a .NET date/time pattern (Language and time), and the rule editor's
// rows (Rules) to and from Graph's messageRule members.

import type { Recipient, RuleActions, RulePredicates } from './api';

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

/** A date in a .NET custom pattern (`M/d/yyyy`, `dddd, MMMM d, yyyy`, `h:mm tt`, ...), English names. */
export function formatPattern(pattern: string, d: Date): string {
  const pad = (n: number, w = 2) => String(n).padStart(w, '0');
  let out = '';
  let i = 0;
  while (i < pattern.length) {
    const c = pattern[i];
    if (c === "'" || c === '"') {
      const end = pattern.indexOf(c, i + 1);
      out += pattern.slice(i + 1, end < 0 ? pattern.length : end);
      i = end < 0 ? pattern.length : end + 1;
      continue;
    }
    if (c === '\\' && i + 1 < pattern.length) {
      out += pattern[i + 1];
      i += 2;
      continue;
    }
    let n = 1;
    while (pattern[i + n] === c) n++;
    const h12 = d.getHours() % 12 || 12;
    switch (c) {
      case 'y':
        out += n <= 2 ? pad(d.getFullYear() % 100) : pad(d.getFullYear(), n);
        break;
      case 'M':
        out += n >= 4 ? MONTHS[d.getMonth()] : n === 3 ? MONTHS[d.getMonth()].slice(0, 3) : n === 2 ? pad(d.getMonth() + 1) : String(d.getMonth() + 1);
        break;
      case 'd':
        out += n >= 4 ? DAYS[d.getDay()] : n === 3 ? DAYS[d.getDay()].slice(0, 3) : n === 2 ? pad(d.getDate()) : String(d.getDate());
        break;
      case 'H':
        out += n >= 2 ? pad(d.getHours()) : String(d.getHours());
        break;
      case 'h':
        out += n >= 2 ? pad(h12) : String(h12);
        break;
      case 'm':
        out += n >= 2 ? pad(d.getMinutes()) : String(d.getMinutes());
        break;
      case 's':
        out += n >= 2 ? pad(d.getSeconds()) : String(d.getSeconds());
        break;
      case 't': {
        const ampm = d.getHours() < 12 ? 'AM' : 'PM';
        out += n >= 2 ? ampm : ampm[0];
        break;
      }
      default:
        out += c.repeat(n);
    }
    i += n;
  }
  return out;
}

// ---------------------------------------------------------------------------------------------- rule rows

export type ValueKind = 'addresses' | 'strings' | 'flag' | 'importance' | 'folder';

export interface RowKind {
  key: string;
  label: string;
  kind: ValueKind;
}

/** The conditions the editor offers (Outlook on the web's "Add a condition" list, the ones exmail runs). */
export const CONDITIONS: RowKind[] = [
  { key: 'fromAddresses', label: 'From', kind: 'addresses' },
  { key: 'sentToAddresses', label: 'To', kind: 'addresses' },
  { key: 'subjectContains', label: 'Subject includes', kind: 'strings' },
  { key: 'bodyOrSubjectContains', label: 'Subject or body includes', kind: 'strings' },
  { key: 'bodyContains', label: 'Message body includes', kind: 'strings' },
  { key: 'senderContains', label: 'Sender address includes', kind: 'strings' },
  { key: 'recipientContains', label: 'Recipient address includes', kind: 'strings' },
  { key: 'headerContains', label: 'Message header includes', kind: 'strings' },
  { key: 'importance', label: 'Importance', kind: 'importance' },
  { key: 'hasAttachments', label: 'Has attachment', kind: 'flag' },
  { key: 'sentToMe', label: "I'm on the To line", kind: 'flag' },
  { key: 'sentCcMe', label: "I'm on the Cc line", kind: 'flag' },
  { key: 'sentToOrCcMe', label: "I'm on the To or Cc line", kind: 'flag' },
  { key: 'notSentToMe', label: "I'm not on the To line", kind: 'flag' },
  { key: 'sentOnlyToMe', label: "I'm the only recipient", kind: 'flag' },
];

export const ACTIONS: RowKind[] = [
  { key: 'moveToFolder', label: 'Move to', kind: 'folder' },
  { key: 'copyToFolder', label: 'Copy to', kind: 'folder' },
  { key: 'delete', label: 'Delete', kind: 'flag' },
  { key: 'permanentDelete', label: 'Permanently delete', kind: 'flag' },
  { key: 'markAsRead', label: 'Mark as read', kind: 'flag' },
  { key: 'markImportance', label: 'Mark with importance', kind: 'importance' },
  { key: 'assignCategories', label: 'Categorize', kind: 'strings' },
  { key: 'forwardTo', label: 'Forward to', kind: 'addresses' },
  { key: 'forwardAsAttachmentTo', label: 'Forward as attachment', kind: 'addresses' },
  { key: 'redirectTo', label: 'Redirect to', kind: 'addresses' },
];

export interface Row {
  key: string;
  /** Text of a list (`;`-separated), an importance, or a folder id; unused for a flag. */
  text: string;
}

export interface RuleRows {
  conditions: Row[];
  actions: Row[];
  stop: boolean;
  /** Members the editor has no row for: kept as they are. */
  extraConditions: Record<string, unknown>;
  extraActions: Record<string, unknown>;
}

function listText(v: unknown, kind: ValueKind): string {
  if (!Array.isArray(v)) return typeof v === 'string' ? v : '';
  if (kind === 'addresses') return (v as Recipient[]).map((r) => r.emailAddress?.address ?? '').filter(Boolean).join('; ');
  return (v as string[]).join('; ');
}

function rowsOf(o: Record<string, unknown>, kinds: RowKind[], skip: string[]): [Row[], Record<string, unknown>] {
  const rows: Row[] = [];
  const extra: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(o)) {
    if (skip.includes(k) || v === null || v === undefined) continue;
    const kind = kinds.find((r) => r.key === k);
    if (!kind) {
      extra[k] = v;
      continue;
    }
    if (kind.kind === 'flag') {
      if (v === true) rows.push({ key: k, text: '' });
      continue;
    }
    if (Array.isArray(v) && v.length === 0) continue;
    rows.push({ key: k, text: listText(v, kind.kind) });
  }
  return [rows, extra];
}

export function toRows(conditions: RulePredicates, actions: RuleActions): RuleRows {
  const [c, extraConditions] = rowsOf(conditions, CONDITIONS, []);
  const [a, extraActions] = rowsOf(actions, ACTIONS, ['stopProcessingRules']);
  return { conditions: c, actions: a, stop: actions.stopProcessingRules === true, extraConditions, extraActions };
}

/** `a; b, c` as entries (empty ones dropped). */
export function splitList(text: string): string[] {
  return text
    .split(/[;,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function valueOf(row: Row, kind: RowKind): unknown {
  switch (kind.kind) {
    case 'flag':
      return true;
    case 'addresses':
      return splitList(row.text).map((address) => ({ emailAddress: { name: address, address } }));
    case 'strings':
      return splitList(row.text);
    default:
      return row.text;
  }
}

/** A row that is complete enough to save (a value where its kind needs one). */
export function rowComplete(row: Row, kinds: RowKind[]): boolean {
  const kind = kinds.find((k) => k.key === row.key);
  if (!kind) return false;
  if (kind.kind === 'flag') return true;
  if (kind.kind === 'addresses' || kind.kind === 'strings') return splitList(row.text).length > 0;
  return row.text !== '';
}

export function fromRows(rows: RuleRows): { conditions: RulePredicates; actions: RuleActions } {
  const conditions: RulePredicates = { ...rows.extraConditions };
  for (const r of rows.conditions) {
    const kind = CONDITIONS.find((k) => k.key === r.key);
    if (kind && rowComplete(r, CONDITIONS)) conditions[r.key] = valueOf(r, kind);
  }
  const actions: RuleActions = { ...rows.extraActions };
  for (const r of rows.actions) {
    const kind = ACTIONS.find((k) => k.key === r.key);
    if (kind && rowComplete(r, ACTIONS)) actions[r.key] = valueOf(r, kind);
  }
  if (rows.stop) actions.stopProcessingRules = true;
  return { conditions, actions };
}

/** A size as Exchange prints it (`ByteQuantifiedSize`): bytes up to 1 KB, then KB, MB, GB with one decimal. */
export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 ? 0 : 1)} ${units[i]}`;
}
