import { describe, expect, it } from 'vitest';
import type { MailFolder } from '../api/types';
import { defaultCountMode, folderCount, folderPath, loadCountModes, matchesRoute, saveCountModes, sortFolders } from './folders';

function f(displayName: string, wellKnownName: string | null = null, id = displayName): MailFolder {
  return { id, displayName, parentFolderId: '1', childFolderCount: 0, unreadItemCount: 0, totalItemCount: 0, sizeInBytes: 0, isHidden: false, wellKnownName };
}

describe('sortFolders', () => {
  it('puts the well-known folders first in Outlook order, then the others by name', () => {
    const input = [
      f('zeta'),
      f('Junk Email', 'junkemail'),
      f('Archive', 'archive'),
      f('Outbox', 'outbox'),
      f('Sent Items', 'sentitems'),
      f('alpha'),
      f('Deleted Items', 'deleteditems'),
      f('Drafts', 'drafts'),
      f('Inbox', 'inbox'),
      f('Conversation History', 'conversationhistory'),
      f('Notes', 'notes'),
      f('Beta'),
    ];
    expect(sortFolders(input).map((x) => x.displayName)).toEqual([
      'Inbox', 'Drafts', 'Sent Items', 'Deleted Items', 'Junk Email', 'Notes', 'Archive', 'Conversation History', 'alpha', 'Beta', 'Outbox', 'zeta',
    ]);
  });

  it('orders on the well-known name, not the (localized) display name', () => {
    const out = sortFolders([f('Gesendete Elemente', 'sentitems'), f('Posteingang', 'inbox'), f('Entwürfe', 'drafts')]);
    expect(out.map((x) => x.wellKnownName)).toEqual(['inbox', 'drafts', 'sentitems']);
  });

  it('sorts numbers naturally and does not change its input', () => {
    const input = [f('Project 10'), f('Project 9')];
    expect(sortFolders(input).map((x) => x.displayName)).toEqual(['Project 9', 'Project 10']);
    expect(input[0].displayName).toBe('Project 10');
  });
});

describe('folder routes', () => {
  it('uses the well-known name for the standard folders and the id for the rest', () => {
    expect(folderPath(f('Inbox', 'inbox', '5'))).toBe('/inbox');
    expect(folderPath(f('Outbox', 'outbox', '9'))).toBe('/folder/9');
    expect(folderPath(f('Notes', 'notes', '10'))).toBe('/folder/10');
    expect(folderPath(f('Projects', null, '12'))).toBe('/folder/12');
  });

  it('matches a route by well-known name or id', () => {
    const inbox = f('Inbox', 'inbox', '5');
    expect(matchesRoute(inbox, { wellKnown: 'Inbox' })).toBe(true);
    expect(matchesRoute(inbox, { id: '5' })).toBe(true);
    expect(matchesRoute(inbox, { id: '6' })).toBe(false);
    expect(matchesRoute(f('Projects', null, '7'), { wellKnown: 'projects' })).toBe(false);
  });
});

describe('folderCount', () => {
  it('shows the unread count, and the total of Drafts in brackets', () => {
    const inbox = { ...f('Inbox', 'inbox'), unreadItemCount: 3, totalItemCount: 9 };
    expect(folderCount(inbox)).toEqual({ text: '3', label: '3 unread' });
    expect(folderCount({ ...inbox, unreadItemCount: 0 })).toBeNull();
    const drafts = { ...f('Drafts', 'drafts'), unreadItemCount: 1, totalItemCount: 2 };
    expect(folderCount(drafts)).toEqual({ text: '[2]', label: '[2] items' });
    expect(folderCount({ ...drafts, totalItemCount: 0 })).toEqual({ text: '1', label: '1 unread' }); // 365: the total only when above 0
  });
});

describe('folder count (365 owa.AppBoot ez / FolderNode)', () => {
  const g = (name: string | null, unread: number, total: number): MailFolder => ({ ...f('x', name), unreadItemCount: unread, totalItemCount: total });
  it('defaults to total for Drafts, Junk Email, Outbox, Notes and to unread elsewhere', () => {
    expect(defaultCountMode('junkemail')).toBe('total');
    expect(defaultCountMode('deleteditems')).toBe('unread');
    expect(folderCount(g('junkemail', 1, 7))).toEqual({ text: '[7]', label: '[7] items' });
    expect(folderCount(g('deleteditems', 0, 3893))).toBeNull();
    expect(folderCount(g('inbox', 4, 90))).toEqual({ text: '4', label: '4 unread' });
  });
  it('follows the user choice and falls back to unread when the total is 0', () => {
    expect(folderCount(g('inbox', 4, 90), 'total')?.text).toBe('[90]');
    expect(folderCount(g('inbox', 4, 0), 'total')?.text).toBe('4');
    expect(folderCount(g('drafts', 2, 5), 'unread')?.text).toBe('2');
  });
  it('reads and writes the choices', () => {
    const store: Record<string, string> = {};
    saveCountModes({ inbox: 'total' }, { setItem: (k, v) => void (store[k] = v) });
    expect(loadCountModes({ getItem: (k) => store[k] ?? null })).toEqual({ inbox: 'total' });
    expect(loadCountModes({ getItem: () => '[1]' })).toEqual({});
  });
});
