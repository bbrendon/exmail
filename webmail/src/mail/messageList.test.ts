import { describe, expect, it } from 'vitest';
import type { MessageSummary } from '../api/types';
import {
  HEADER_HEIGHT,
  ROW_HEIGHT,
  ROW_HEIGHT_ATTACHMENTS,
  applyPatch,
  buildRows,
  formatListTime,
  formatSize,
  groupLabel,
  messageRowHeight,
  moveSelection,
  removeMessage,
  rowOffsets,
  scrollToShow,
  selectionAfterRemoval,
  senderName,
  shownMessages,
  stepStop,
  visibleRange,
} from './messageList';

// Wednesday, 17 December 2025, 15:30 local time.
const NOW = new Date(2025, 11, 17, 15, 30);
const at = (y: number, mo: number, d: number, h = 9) => new Date(y, mo, d, h, 0);

function msg(id: string, received: Date, extra: Partial<MessageSummary> = {}): MessageSummary {
  return {
    id,
    parentFolderId: '1',
    conversationId: 'c',
    subject: `s${id}`,
    bodyPreview: '',
    from: { emailAddress: { name: 'Carol', address: 'carol@example.net' } },
    toRecipients: [],
    receivedDateTime: received.toISOString(),
    sentDateTime: null,
    isRead: false,
    isDraft: false,
    flag: { flagStatus: 'notFlagged' },
    hasAttachments: false,
    importance: 'normal',
    ...extra,
  };
}

describe('groupLabel', () => {
  it('labels today, yesterday, this week, last week, then months', () => {
    expect(groupLabel(at(2025, 11, 17, 0), NOW)).toBe('Today');
    expect(groupLabel(at(2025, 11, 18), NOW)).toBe('Today'); // the future counts as today
    expect(groupLabel(at(2025, 11, 16, 23), NOW)).toBe('Yesterday');
    // The week starts on Sunday the 14th.
    expect(groupLabel(at(2025, 11, 15), NOW)).toBe('This Week');
    expect(groupLabel(at(2025, 11, 14), NOW)).toBe('This Week');
    expect(groupLabel(at(2025, 11, 13), NOW)).toBe('Last Week');
    expect(groupLabel(at(2025, 11, 7), NOW)).toBe('Last Week');
    expect(groupLabel(at(2025, 11, 6), NOW, 'en-US')).toBe('This Month');
    expect(groupLabel(at(2025, 10, 30), NOW, 'en-US')).toBe('Last Month');
    expect(groupLabel(at(2025, 9, 31), NOW, 'en-US')).toBe('October');
    expect(groupLabel(at(2024, 10, 30), NOW, 'en-US')).toBe('2024');
    expect(groupLabel(at(2024, 11, 5), new Date(2025, 0, 30), 'en-US')).toBe('Last Month');
  });

  it('on a Sunday, yesterday is already last week', () => {
    const sunday = new Date(2025, 11, 14, 10);
    expect(groupLabel(at(2025, 11, 13), sunday)).toBe('Yesterday');
    expect(groupLabel(at(2025, 11, 12), sunday)).toBe('Last Week');
    expect(groupLabel(at(2025, 11, 7), sunday)).toBe('Last Week');
    expect(groupLabel(at(2025, 11, 6), sunday, 'en-US')).toBe('This Month');
  });
});

describe('formatListTime', () => {
  it('shows the time today, the weekday this week, the date otherwise', () => {
    expect(formatListTime(new Date(2025, 11, 17, 9, 5), NOW, 'en-US')).toBe('9:05 AM');
    expect(formatListTime(new Date(2025, 11, 15, 14, 0), NOW, 'en-US')).toBe('Mon 2:00 PM');
    expect(formatListTime(new Date(2025, 10, 22, 14, 0), NOW, 'en-US')).toBe('Sat, 11/22');
    expect(formatListTime(new Date(2024, 10, 22, 14, 0), NOW, 'en-US')).toBe('11/22/2024');
  });
});

describe('buildRows', () => {
  it('puts a header before each group, in list order', () => {
    const list = [msg('1', at(2025, 11, 17)), msg('2', at(2025, 11, 17, 8)), msg('3', at(2025, 11, 16)), msg('4', at(2025, 10, 2))];
    const rows = buildRows(list, NOW, 'en-US');
    expect(rows.map((r) => (r.kind === 'header' ? `#${r.label}` : r.message.id))).toEqual(['#Today', '1', '2', '#Yesterday', '3', '#Last Month', '4']);
    expect(buildRows([], NOW)).toEqual([]);
  });

  it('puts pinned messages in a group of their own, and groups by the sorted column with unique keys', () => {
    const list = [msg('1', at(2025, 10, 2), { isPinned: true }), msg('2', at(2025, 11, 17))];
    const heads = (rows: ReturnType<typeof buildRows>) => rows.flatMap((r) => (r.kind === 'header' ? [r.label] : []));
    expect(heads(buildRows(list, NOW, 'en-US', undefined, undefined, { column: 'date', pinned: true }))).toEqual(['Pinned', 'Today']);
    expect(heads(buildRows(list, NOW, 'en-US'))).toEqual(['Last Month', 'Today']);
    const from = (id: string, name: string) => msg(id, at(2025, 11, 17), { from: { emailAddress: { name, address: 'x@example.net' } } });
    const rows = buildRows([from('1', 'Ann'), from('2', 'ann'), from('3', 'Bob'), from('4', 'Ann')], NOW, 'en-US', undefined, undefined, { column: 'from', pinned: false });
    expect(heads(rows)).toEqual(['Ann', 'Bob', 'Ann']);
    expect(new Set(rows.map((r) => r.key)).size).toBe(rows.length);
  });

  it('hides the messages of a collapsed group but keeps its header and count', () => {
    const list = [msg('1', at(2025, 11, 17)), msg('2', at(2025, 11, 17, 8)), msg('3', at(2025, 11, 16))];
    const rows = buildRows(list, NOW, 'en-US', new Set(['Today']));
    expect(rows.map((r) => (r.kind === 'header' ? `#${r.label}${r.collapsed ? '-' : '+'}${r.count}` : r.message.id))).toEqual(['#Today-2', '#Yesterday+1', '3']);
    expect(shownMessages(rows).map((m) => m.id)).toEqual(['3']);
  });
});

describe('virtual window', () => {
  const list = Array.from({ length: 100 }, (_, i) => msg(String(i), new Date(NOW.getTime() - i * 3_600_000)));
  const rows = buildRows(list, NOW, 'en-US');
  const offsets = rowOffsets(rows);

  it('sums the row heights', () => {
    const headers = rows.filter((r) => r.kind === 'header').length;
    expect(offsets[rows.length]).toBe(headers * HEADER_HEIGHT + 100 * ROW_HEIGHT);
    expect(offsets[0]).toBe(0);
    expect(offsets[1]).toBe(HEADER_HEIGHT);
    expect([HEADER_HEIGHT, ROW_HEIGHT]).toEqual([29, 72]);
  });

  it('makes rows with attachment chips 108px tall', () => {
    const withChips = msg('a', NOW, { attachmentPreviews: [{ name: 'x.pdf', contentType: 'application/pdf', size: 3 }] });
    const plain = msg('b', NOW, { attachmentPreviews: [] });
    expect([messageRowHeight(withChips), messageRowHeight(plain), messageRowHeight(msg('c', NOW))]).toEqual([ROW_HEIGHT_ATTACHMENTS, ROW_HEIGHT, ROW_HEIGHT]);
    expect(ROW_HEIGHT_ATTACHMENTS).toBe(108);
    const o = rowOffsets(buildRows([withChips, plain], NOW, 'en-US'));
    expect(o).toEqual([0, HEADER_HEIGHT, HEADER_HEIGHT + 108, HEADER_HEIGHT + 108 + 72]);
  });

  it('draws only the rows near the viewport', () => {
    const [s, e] = visibleRange(offsets, 0, 600, 0);
    expect(s).toBe(0);
    expect(offsets[e - 1]).toBeLessThan(600);
    expect(offsets[e]).toBeGreaterThanOrEqual(600);
    const [s2, e2] = visibleRange(offsets, 3000, 600, 200);
    expect(offsets[s2 + 1]).toBeGreaterThan(2800);
    expect(offsets[s2]).toBeLessThanOrEqual(2800);
    expect(e2 - s2).toBeLessThan(20);
    const [s3, e3] = visibleRange(offsets, 1e9, 600, 0);
    expect([s3, e3]).toEqual([rows.length - 1, rows.length]);
    expect(visibleRange([0], 0, 600)).toEqual([0, 0]);
  });

  it('scrolls a row into view only when needed', () => {
    expect(scrollToShow(offsets, 1, 0, 600)).toBeNull();
    expect(scrollToShow(offsets, 30, 0, 600)).toBe(offsets[31] - 600);
    expect(scrollToShow(offsets, 2, 5000, 600)).toBe(offsets[2]);
  });
});

describe('selection and local updates', () => {
  const list = [msg('a', NOW), msg('b', NOW), msg('c', NOW)];

  it('moves with the arrow keys and stops at the ends', () => {
    expect(moveSelection(list, undefined, 1)).toBe('a');
    expect(moveSelection(list, 'a', 1)).toBe('b');
    expect(moveSelection(list, 'c', 1)).toBe('c');
    expect(moveSelection(list, 'a', -1)).toBe('a');
    expect(moveSelection([], 'a', 1)).toBeUndefined();
  });

  it('selects the next message after a delete, else the previous one', () => {
    expect(selectionAfterRemoval(list, 'a')).toBe('b');
    expect(selectionAfterRemoval(list, 'c')).toBe('b');
    expect(selectionAfterRemoval([list[0]], 'a')).toBeUndefined();
    expect(removeMessage(list, 'b').map((m) => m.id)).toEqual(['a', 'c']);
  });

  it('applies read and flag changes to one message', () => {
    const next = applyPatch(list, 'b', { isRead: true, flag: { flagStatus: 'flagged' } });
    expect(next[1].isRead).toBe(true);
    expect(next[1].flag.flagStatus).toBe('flagged');
    expect(next[0]).toBe(list[0]);
    expect(applyPatch(list, 'b', { isRead: false })[1].flag.flagStatus).toBe('notFlagged');
  });

  it('names the sender and sizes files', () => {
    expect(senderName(list[0])).toBe('Carol');
    expect(senderName({ from: { emailAddress: { name: '', address: 'x@y.z' } } })).toBe('x@y.z');
    expect(senderName({ from: null })).toBe('(Unknown sender)');
    expect(formatSize(100)).toBe('100 B');
    expect(formatSize(12 * 1024)).toBe('12 KB');
    expect(formatSize(3.5 * 1024 * 1024)).toBe('3.5 MB');
  });
});

describe('text size', () => {
  it('scales the row heights and keeps Medium at the measured size', async () => {
    const { rowMetrics } = await import('./messageList');
    expect(rowMetrics('roomy').height).toBe(72);
    expect(rowMetrics('roomy', 'medium').zoom).toBe(1);
    expect(rowMetrics('roomy', 'large').height).toBeGreaterThan(72);
    expect(rowMetrics('roomy', 'small').height).toBeLessThan(72);
    expect(rowMetrics('compact', 'large').showPreview).toBe(false);
  });
});

describe('stepStop (group headers take part in keyboard navigation)', () => {
  const list = [msg('1', at(2025, 11, 17)), msg('2', at(2025, 11, 17, 8)), msg('3', at(2025, 11, 16))];
  const name = (s: ReturnType<typeof stepStop>) => (s ? ('header' in s ? `#${s.header}` : s.message) : undefined);
  it('walks header, messages, next header, messages', () => {
    const rows = buildRows(list, NOW, 'en-US');
    let cur = stepStop(rows, undefined, 1);
    expect(name(cur)).toBe('1');
    const seen = [name(cur)];
    for (let i = 0; i < 6; i++) {
      cur = stepStop(rows, cur, 1);
      seen.push(name(cur));
    }
    expect(seen).toEqual(['1', '2', '#Yesterday', '3', '3', '3', '3']);
    expect(name(stepStop(rows, { message: '1' }, -1))).toBe('#Today');
    expect(name(stepStop(rows, { header: 'Today' }, -1))).toBe('#Today');
    expect(name(stepStop(rows, { header: 'Yesterday' }, -1))).toBe('2');
    expect(name(stepStop(rows, { header: 'Today' }, 1))).toBe('1');
  });
  it('a collapsed header is one stop', () => {
    const rows = buildRows(list, NOW, 'en-US', new Set(['Today']));
    expect(name(stepStop(rows, { header: 'Today' }, 1))).toBe('#Yesterday');
    expect(name(stepStop(rows, { header: 'Yesterday' }, -1))).toBe('#Today');
  });
});
