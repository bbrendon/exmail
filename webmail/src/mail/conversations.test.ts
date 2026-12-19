import { describe, expect, it } from 'vitest';
import type { ConversationSummary, MessageSummary } from '../api/types';
import { canExpand, expandIds, initialExpanded, patchRow, patchThread, rowFromConversation, rowOf, topicOf } from './conversations';
import { CHILD_HEIGHT, buildRows, messageRowHeight, rowMetrics, rowOffsets } from './messageList';
import { markReadDelay } from './viewPrefs';
import { toggledCategories, withCategory } from './categories/store';
import { categoryChecks } from './categories/Categorize';
import { categoryColor } from './categories/colors';
import { printDocument } from './print';

function msg(id: string, over: Partial<MessageSummary> = {}): MessageSummary {
  return {
    id,
    parentFolderId: '10',
    conversationId: 'c'.repeat(32),
    subject: 'Project X',
    bodyPreview: `text ${id}`,
    from: { emailAddress: { name: `Sender ${id}`, address: `${id}@example.net` } },
    toRecipients: [],
    receivedDateTime: '2026-12-13T10:00:00Z',
    sentDateTime: null,
    isRead: true,
    isDraft: false,
    flag: { flagStatus: 'notFlagged' },
    hasAttachments: false,
    importance: 'normal',
    ...over,
  };
}

function conv(over: Partial<ConversationSummary> = {}): ConversationSummary {
  return {
    id: 'c'.repeat(32),
    topic: 'Project X',
    lastDeliveredDateTime: '2026-12-13T10:00:00Z',
    hasAttachments: false,
    uniqueSenders: ['Carol', 'Alice'],
    messageCount: 2,
    unreadCount: 1,
    globalMessageCount: 3,
    globalUnreadCount: 1,
    messageIds: ['3', '1'],
    message: msg('3', { isRead: true }),
    ...over,
  };
}

describe('conversation rows', () => {
  it('stand for all of their messages in the folder', () => {
    const row = rowFromConversation(conv());
    expect(row.id).toBe('3');
    expect(row.isRead).toBe(false); // one of its messages is unread
    expect(canExpand(row)).toBe(true);
    expect(expandIds([row, msg('7')], ['3', '7'])).toEqual(['3', '1', '7']);
    expect(canExpand(rowFromConversation(conv({ messageCount: 1, globalMessageCount: 1, messageIds: ['3'] })))).toBe(false);
  });

  it('find the row of a message of the folder or of a loaded thread', () => {
    const row = rowFromConversation(conv());
    expect(rowOf([row], {}, '1')).toBe(row);
    expect(rowOf([row], {}, '2')).toBeUndefined();
    expect(rowOf([row], { ['c'.repeat(32)]: [msg('3'), msg('2', { parentFolderId: '20' }), msg('1')] }, '2')).toBe(row);
  });

  it('patch the read state of the whole conversation', () => {
    const row = rowFromConversation(conv());
    const read = patchRow(row, { isRead: true });
    expect(read.isRead).toBe(true);
    expect(read.conversation?.unreadCount).toBe(0);
    expect(patchRow(read, { isRead: false }).conversation?.unreadCount).toBe(2);
    expect(patchRow(row, { categories: ['Red'] }).categories).toEqual(['Red']);
    // Pin and the flag's third state are local changes too.
    expect(patchRow(row, { isPinned: true }).isPinned).toBe(true);
    expect(patchRow(patchRow(row, { isPinned: true }), { isPinned: false }).isPinned).toBe(false);
    expect(patchRow(row, { flag: { flagStatus: 'complete' } }).flag.flagStatus).toBe('complete');
    expect(patchThread([msg('1'), msg('2')], new Set(['1']), { isPinned: true }).map((m) => m.isPinned)).toEqual([true, undefined]);
    expect(patchThread([msg('1'), msg('2')], new Set(['2']), { flag: { flagStatus: 'flagged' } }).map((m) => m.flag.flagStatus)).toEqual(['notFlagged', 'flagged']);
  });

  it('open the chosen card (else the newest) and the unread ones', () => {
    const t = [msg('3'), msg('2', { isRead: false }), msg('1')];
    expect([...initialExpanded(t, undefined)].sort()).toEqual(['2', '3']);
    expect([...initialExpanded(t, '1')].sort()).toEqual(['1', '2']);
  });

  it('take the topic of a subject', () => {
    expect(topicOf('RE: Project X')).toBe('Project X');
    expect(topicOf('Re: Re: Project X')).toBe('Re: Project X');
    expect(topicOf('Project: X')).toBe('Project: X');
  });

  it('list the expanded conversation under its row', () => {
    const row = rowFromConversation(conv());
    const rows = buildRows([row], new Date('2026-12-13T12:00:00Z'), 'en-US', new Set(), new Map([['3', [msg('3'), msg('2'), msg('1')]]]));
    expect(rows.map((r) => r.kind)).toEqual(['header', 'message', 'child', 'child', 'child']);
    const offsets = rowOffsets(rows);
    expect(offsets[rows.length]).toBe(29 + 72 + 3 * CHILD_HEIGHT);
  });
});

describe('density', () => {
  it('sets the row heights', () => {
    const chips = { attachmentPreviews: [{ name: 'a.pdf', contentType: 'application/pdf', size: 1 }] };
    expect(messageRowHeight(chips, rowMetrics('roomy'))).toBe(108);
    expect(messageRowHeight({}, rowMetrics('roomy'))).toBe(72);
    expect(rowMetrics('cozy').height).toBeLessThan(72);
    expect(messageRowHeight(chips, rowMetrics('compact'))).toBe(rowMetrics('compact').height);
    expect(rowMetrics('compact').showPreview).toBe(false);
  });
});

describe('mark as read', () => {
  it('follows Message handling', () => {
    expect(markReadDelay({ markAsRead: 'onSelectionChange', markAsReadDelaySeconds: 5 })).toBe(0);
    expect(markReadDelay({ markAsRead: 'delayed', markAsReadDelaySeconds: 5 })).toBe(5);
    expect(markReadDelay({ markAsRead: 'delayed', markAsReadDelaySeconds: 99 })).toBe(30);
    expect(markReadDelay({ markAsRead: 'never', markAsReadDelaySeconds: 5 })).toBeNull();
  });
});

describe('categories', () => {
  it('toggle on all unless all have it', () => {
    expect(toggledCategories([['Red'], []], 'red').on).toBe(true);
    expect(toggledCategories([['Red'], ['RED', 'Blue']], 'red').on).toBe(false);
    expect(withCategory(['Red', 'Blue'], 'red', false)).toEqual(['Blue']);
    expect(withCategory(['Blue'], 'Red', true)).toEqual(['Blue', 'Red']);
    expect(withCategory(undefined, 'Red', true)).toEqual(['Red']);
  });

  it('check the categories every message has', () => {
    const master = [
      { id: 'a', displayName: 'Red category', color: 'preset0' },
      { id: 'b', displayName: 'Project', color: 'none' },
    ];
    const checks = categoryChecks(master, [{ categories: ['red category', 'Project'] }, { categories: ['Red category'] }]);
    expect(checks.map((c) => c.checked)).toEqual([true, false]);
    expect(categoryChecks(master, []).some((c) => c.checked)).toBe(false);
  });

  it('colour presets', () => {
    expect(categoryColor('preset0').name).toBe('Red');
    expect(categoryColor('preset24').name).toBe('Dark cranberry');
    expect(categoryColor('preset3').fg).toBe('#000000');
    expect(categoryColor('none').id).toBe('none');
    expect(categoryColor('bogus').id).toBe('none');
  });
});

describe('print', () => {
  it('builds a script-free page with the header block', () => {
    const doc = printDocument(
      {
        ...msg('1', { subject: 'Hello <b>', ccRecipients: [] } as Partial<MessageSummary>),
        body: { contentType: 'text', content: 'a <script>x</script>' },
        hasBlockedImages: false,
        ccRecipients: [],
        bccRecipients: [],
        replyTo: [],
        attachments: [{ id: 'x', name: 'deck.pdf', contentType: 'application/pdf', size: 2048, isInline: false }],
        toRecipients: [{ emailAddress: { name: 'Bob', address: 'bob@example.com' } }],
      },
      'Segoe UI',
    );
    expect(doc).toContain("script-src 'none'");
    expect(doc).toContain('<h1>Hello &lt;b&gt;</h1>');
    expect(doc).toContain('a &lt;script&gt;x&lt;/script&gt;');
    expect(doc).toContain('Bob &lt;bob@example.com&gt;');
    expect(doc).toContain('deck.pdf (2 KB)');
  });
});
