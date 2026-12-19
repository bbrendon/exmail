// The rollup row of the Focused tab (M365 Outlook on the web, owa.AppBoot `RollupContainer`): while Focused is shown
// and mail has arrived in Other, a row "Other Emails (n)" with the senders at the top of the list; a click switches to
// Other, its X dismisses it until more mail arrives there.

import type { MessageSummary } from '../api/types';
import { senderName } from './messageList';

/** The distinct sender names of the newest unread messages of Other, at most `count` messages back. */
export function newSenders(other: readonly MessageSummary[], count: number): string[] {
  const names: string[] = [];
  for (const m of other.filter((x) => !x.isRead).slice(0, Math.max(0, count))) {
    const n = senderName(m);
    if (n && !names.includes(n)) names.push(n);
  }
  return names;
}

/** 365's rollup title (locale X27Igd "Other Emails ({0})"; the count is capped as "99+", owa.AppBoot `qF`/`b`). */
export function rollupTitle(count: number): string {
  return `Other Emails (${count > 99 ? '99+' : count})`;
}

/** The sender line of the rollup: the unique senders joined with "; " (GetFolderChangeDigest RecentUniqueSenders). */
export function rollupSenders(names: readonly string[]): string {
  return names.join('; ');
}

/** What the bar does with a new unread count of Other: `base` is the count the user has seen (the Other tab was
 * opened, or the Inbox loaded); the bar shows while the count is above it, and the base follows the count down. */
export function nextBar(base: number | undefined, unread: number): { base: number; fresh: number } {
  const b = base === undefined ? unread : Math.min(base, unread);
  return { base: b, fresh: unread - b };
}
