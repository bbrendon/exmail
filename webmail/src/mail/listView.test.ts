import { describe, expect, it } from 'vitest';
import type { MessageSummary } from '../api/types';
import type { ListMessage } from './conversations';
import { COLUMNS, DEFAULT_SORT, FILTERS, FILTER_ORDER, columnGroup, columnsFor, directionLabel, effectiveSort, loadSort, pickColumn, saveSort, showsPinned, sizeGroup, subjectGroup, typeGroup, viewQuery } from './listView';

const msg = (extra: Partial<ListMessage> = {}): ListMessage => ({
  id: '1',
  parentFolderId: '1',
  conversationId: 'c',
  subject: 's',
  bodyPreview: '',
  from: { emailAddress: { name: '', address: 'carol@example.net' } },
  toRecipients: [],
  receivedDateTime: '2026-12-01T00:00:00Z',
  sentDateTime: null,
  isRead: true,
  isDraft: false,
  flag: { flagStatus: 'notFlagged' },
  hasAttachments: false,
  importance: 'normal',
  ...extra,
});

describe('the Sort menu', () => {
  it('offers To for sent mail and drafts, and the flag for conversations only', () => {
    const labels = (w: string, c: boolean) => columnsFor(w, c).map((x) => COLUMNS[x].label);
    expect(labels('inbox', true)).toEqual(['Date', 'From', 'Category', 'Flag status', 'Size', 'Importance', 'Subject', 'Type']);
    expect(labels('sentitems', false)).toEqual(['Date', 'To', 'Category', 'Size', 'Importance', 'Subject', 'Type']);
    expect(labels('drafts', false)[1]).toBe('To');
  });

  it('starts a column with its own direction and keeps the direction of the current one', () => {
    expect(pickColumn(DEFAULT_SORT, 'from')).toEqual({ column: 'from', desc: false });
    expect(pickColumn({ column: 'from', desc: true }, 'size')).toEqual({ column: 'size', desc: true });
    expect(pickColumn({ column: 'date', desc: false }, 'date')).toEqual({ column: 'date', desc: false });
    expect(columnsFor('inbox', true).filter((c) => pickColumn({ column: 'to', desc: false }, c).desc)).toEqual(['date', 'category', 'flag', 'size', 'importance']);
    expect(directionLabel(DEFAULT_SORT)).toBe('Newest on top');
    expect(directionLabel({ column: 'importance', desc: false })).toBe('Low on top');
  });

  it('falls back to the date when the folder cannot show the remembered column', () => {
    const by = (column: 'from' | 'flag') => ({ column, desc: true });
    expect(effectiveSort(by('from'), 'inbox', true)).toEqual(by('from'));
    expect(effectiveSort(by('from'), 'sentitems', true)).toEqual(DEFAULT_SORT);
    expect(effectiveSort(by('flag'), 'inbox', false)).toEqual(DEFAULT_SORT);
    expect(effectiveSort(undefined, 'inbox', true)).toEqual(DEFAULT_SORT);
  });

  it('remembers the order per folder and reads only what it wrote', () => {
    const data: Record<string, string> = {};
    const storage = { getItem: (k: string) => data[k] ?? null, setItem: (k: string, v: string) => void (data[k] = v) };
    saveSort('a/inbox', { column: 'size', desc: false }, storage);
    saveSort('a/7', { column: 'from', desc: true }, storage);
    expect([loadSort('a/inbox', storage), loadSort('a/7', storage), loadSort('a/8', storage), loadSort('constructor', storage)]).toEqual([{ column: 'size', desc: false }, { column: 'from', desc: true }, undefined, undefined]);
    saveSort('a/inbox', DEFAULT_SORT, storage);
    expect(loadSort('a/inbox', storage)).toBeUndefined();
    for (const bad of ['{', '[]', '{"a/7":null}', '{"a/7":{"column":"x","desc":true}}', '{"a/7":{"column":"from"}}']) {
      data['exmail.webmail.sorts'] = bad;
      expect(loadSort('a/7', storage)).toBeUndefined();
    }
  });

  it('shows pinned messages on top newest first only, and not in every folder', () => {
    expect(showsPinned(DEFAULT_SORT, 'inbox')).toBe(true);
    expect(showsPinned({ column: 'date', desc: false }, 'inbox')).toBe(false);
    expect(showsPinned(DEFAULT_SORT, 'archive')).toBe(false);
  });
});

describe('viewQuery', () => {
  it('names the filter and the order, and nothing for the plain list', () => {
    expect(viewQuery(undefined, 'all', DEFAULT_SORT)).toBe('');
    expect(decodeURIComponent(viewQuery('other', 'unread', { column: 'from', desc: false }, ['3', '4']))).toBe("&$filter=inferenceClassification eq 'other' and isRead eq false&$orderby=from asc&keep=3,4");
    expect(viewQuery(undefined, 'flagged', DEFAULT_SORT, ['3'])).not.toContain('keep');
    expect(viewQuery(undefined, 'unread', DEFAULT_SORT, Array.from({ length: 900 }, (_, i) => `${i}`)).split('keep=')[1].split(',')).toHaveLength(500);
  });

  it('lists the filters in order', () => {
    expect(FILTER_ORDER.map((f) => FILTERS[f].label)).toEqual(['All', 'Unread', 'Flagged', 'To me', 'Has files', 'Mentions me', 'Has calendar invites']);
  });
});

describe('group headers', () => {
  it('by size', () => {
    expect([0, 10240, 10241, 25601, 1048577, 5242881, 0xa00001, 0x1900001].map(sizeGroup)).toEqual([
      'Tiny ( < 10 KB)',
      'Tiny ( < 10 KB)',
      'Small (10 - 25 KB)',
      'Medium (25 KB - 1 MB)',
      'Large (1 - 5 MB)',
      'Very large (5 - 10 MB)',
      'Huge (10 - 25 MB)',
      'Enormous ( > 25 MB)',
    ]);
    expect(columnGroup(msg({ size: 1, conversation: { id: 'c', messageCount: 2, unreadCount: 0, globalMessageCount: 2, uniqueSenders: [], messageIds: ['1'], size: 30000 } }), 'size')).toBe('Medium (25 KB - 1 MB)');
  });

  it('by type and subject', () => {
    expect(['IPM.Schedule.Meeting.Resp.Tent', 'IPM.Schedule.Meeting.Notification.Forward', 'IPM.Note.SMIME', 'REPORT.IPM.Note.NDR', 'REPORT.IPM.Note.IPNRN', ''].map(typeGroup)).toEqual([
      'Meeting Tentative Acceptance',
      'Meeting Request',
      'Message',
      'Undelivered Report',
      'Other',
      'Other',
    ]);
    expect(['RE: Fw: re: Plan', 'Plan', 'Re: ', ''].map(subjectGroup)).toEqual(['Plan', 'Plan', 'None', 'None']);
  });

  it('by people, category, flag and importance', () => {
    const to: MessageSummary['toRecipients'] = [{ emailAddress: { name: 'Zoe', address: 'z@example.net' } }];
    expect([columnGroup(msg(), 'from'), columnGroup(msg({ from: null }), 'from'), columnGroup(msg({ toRecipients: to }), 'to'), columnGroup(msg(), 'to')]).toEqual(['carol@example.net', '[Unknown]', 'Zoe', '[Unknown]']);
    expect([columnGroup(msg(), 'category'), columnGroup(msg({ categories: ['Red', 'Blue'] }), 'category')]).toEqual(['None', 'Red']);
    expect((['complete', 'flagged', 'notFlagged'] as const).map((flagStatus) => columnGroup(msg({ flag: { flagStatus } }), 'flag'))).toEqual(['Completed', 'Followup Flag', 'Unflagged']);
    expect(columnGroup(msg({ importance: 'high' }), 'importance')).toBe('High');
  });
});
