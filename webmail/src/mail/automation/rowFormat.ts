// Conditional formatting of the message list (Settings > Mail > Conditional formatting; 365 locale `lYRNYd`,
// "Create conditional formatting rules to personalize colors of your incoming messages."). Pure: the list calls
// `rowFormat(message, rules)` per row.

import type { MessageSummary } from '../../api/types';
import type { FormatRule } from './types';

export interface RowStyle {
  color: string;
  fontWeight?: 'bold';
  fontStyle?: 'italic';
}

function has(hay: string | undefined, needle: string | undefined): boolean {
  const n = needle?.trim().toLowerCase();
  return !n || (hay ?? '').toLowerCase().includes(n);
}

/** Whether every condition of the rule holds for the message. */
export function ruleMatches(m: MessageSummary, r: FormatRule): boolean {
  if (!r.enabled) return false;
  const from = `${m.from?.emailAddress.name ?? ''} ${m.from?.emailAddress.address ?? ''}`;
  const to = (m.toRecipients ?? []).map((x) => `${x.emailAddress.name} ${x.emailAddress.address}`).join(' ');
  if (!has(from, r.from) || !has(m.subject, r.subject) || !has(to, r.to)) return false;
  if (r.unread && m.isRead) return false;
  if (r.hasAttachments && !m.hasAttachments) return false;
  if (r.importanceHigh && m.importance !== 'high') return false;
  if (r.flagged && m.flag.flagStatus !== 'flagged') return false;
  // A rule without any condition would colour everything: it colours nothing.
  return !!(r.from?.trim() || r.subject?.trim() || r.to?.trim() || r.unread || r.hasAttachments || r.importanceHigh || r.flagged);
}

/** The style of the first rule that matches (rules run in their order), or undefined. */
export function rowFormat(m: MessageSummary, rules: FormatRule[] | undefined): RowStyle | undefined {
  const r = rules?.find((x) => ruleMatches(m, x));
  if (!r || !/^#[0-9a-fA-F]{6}$/.test(r.color)) return undefined;
  return { color: r.color, ...(r.bold ? { fontWeight: 'bold' as const } : {}), ...(r.italic ? { fontStyle: 'italic' as const } : {}) };
}
