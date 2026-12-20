import { afterEach, describe, expect, it } from 'vitest';
import { ApiClient } from '../api/client';
import { WEEK_START, WORK_DAYS, setCalendarPrefs, viewDays, weekdayHeads } from '../calendar/dates';
import { initialMode, resolveTheme } from '../theme';
import { SettingsApi } from './api';
import { answerBody, fontStyle, newMessageBody, type ComposePrefs } from './compose';
import { calendarPrefsOf, clockMinutes } from './context';
import { CONDITIONS, fromRows, rowComplete, splitList, toRows, formatPattern } from './format';
import { DEFAULT_LOCAL_PREFS, LOCAL_PREFS_KEY, noticeDuration, orderedName, readLocalPrefs } from './local';
import { resolvePage, searchPages } from './SettingsDialog';
import { accessText, storageSummary } from './pages/Account';
import { groupRole } from './pages/GeneralExtra';
import { forwardingProblem } from './pages/MailExtra';
import { formatBytes } from './format';
import { freshMessages, notificationText } from './notify';
import type { MessageSummary } from '../api/types';

function memory(init: Record<string, string> = {}) {
  const data = { ...init };
  return { getItem: (k: string) => data[k] ?? null, setItem: (k: string, v: string) => void (data[k] = v), data };
}

describe('theme mode', () => {
  it('reads light, dark and system, and falls back to the system', () => {
    expect(initialMode(memory({ 'exmail.webmail.theme': 'dark' }))).toBe('dark');
    expect(initialMode(memory({ 'exmail.webmail.theme': 'system' }))).toBe('system');
    expect(initialMode(memory({ 'exmail.webmail.theme': 'pink' }))).toBe('system');
    expect(initialMode(memory())).toBe('system');
  });
  it('resolves the system mode by the media query', () => {
    expect(resolveTheme('system', true)).toBe('dark');
    expect(resolveTheme('system', false)).toBe('light');
    expect(resolveTheme('light', true)).toBe('light');
  });
});

describe('local prefs', () => {
  it('keeps only known values', () => {
    expect(readLocalPrefs(memory())).toEqual(DEFAULT_LOCAL_PREFS);
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"density":"compact","peopleOrder":"lastFirst","focusedInbox":false,"conversationView":false}' }))).toEqual({
      ...DEFAULT_LOCAL_PREFS,
      density: 'compact',
      textSize: 'medium',
      peopleOrder: 'lastFirst',
      conversationView: false,
      ribbon: 'simplified',
      folderPaneOpen: true,
      messagePreview: true,
      showDeletedItems: false,
      searchScope: 'all',
      recentSearches: true,
    });
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"ribbon":"classic"}' })).ribbon).toBe('classic');
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"ribbon":"wide"}' })).ribbon).toBe('simplified');
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"textSize":"large"}' })).textSize).toBe('large');
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"textSize":"huge"}' })).textSize).toBe('medium');
    // Conversation view is Outlook's default.
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"conversationView":"yes"}' })).conversationView).toBe(true);
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"density":"huge","peopleOrder":7}' }))).toEqual(DEFAULT_LOCAL_PREFS);
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: 'not json' }))).toEqual(DEFAULT_LOCAL_PREFS);
  });
  it('orders names by last name when both parts are known', () => {
    expect(orderedName({ displayName: 'Ann Lee', givenName: 'Ann', surname: 'Lee' }, 'lastFirst')).toBe('Lee, Ann');
    expect(orderedName({ displayName: 'Ann Lee', givenName: 'Ann', surname: 'Lee' }, 'firstLast')).toBe('Ann Lee');
    expect(orderedName({ displayName: 'Support', givenName: '', surname: '' }, 'lastFirst')).toBe('Support');
  });
});

const prefs = (over: Partial<ComposePrefs['signature']> = {}, font: Partial<ComposePrefs['font']> = {}): ComposePrefs => ({
  signature: { html: '<p>Bob <b>B</b></p>', autoAddOnNew: true, autoAddOnReply: true, ...over },
  font: { fontName: 'Calibri', fontSize: 3, fontColor: '#000000', fontFlags: 0, format: 'html', ...font },
});

describe('signature', () => {
  it('goes into a new message when chosen', () => {
    expect(newMessageBody('<div><br></div>', prefs())).toBe('<div><br></div><div><br></div><div id="Signature"><p>Bob <b>B</b></p></div>');
    expect(newMessageBody('<div><br></div>', prefs({ autoAddOnNew: false }))).toBe('<div><br></div>');
    expect(newMessageBody('<div><br></div>', prefs({ html: '  ' }))).toBe('<div><br></div>');
    expect(newMessageBody('<div><br></div>', null)).toBe('<div><br></div>');
  });
  it('goes above the quoted original of a reply', () => {
    const reply = '<div><br></div><div id="appendonsend"></div><hr><div id="divRplyFwdMsg">x</div>';
    expect(answerBody(reply, prefs())).toBe('<div><br></div><div><br></div><div id="Signature"><p>Bob <b>B</b></p></div><div id="appendonsend"></div><hr><div id="divRplyFwdMsg">x</div>');
    expect(answerBody(reply, prefs({ autoAddOnReply: false }))).toBeNull();
  });
  it('uses the default font when it is not Exchange default', () => {
    expect(fontStyle(prefs().font)).toBeNull();
    expect(fontStyle(prefs({}, { fontName: 'Arial', fontSize: 5, fontColor: '#FF0000' }).font)).toBe('font-family: "Arial"; font-size: 18pt; color: #FF0000;');
    expect(fontStyle(prefs({}, { fontName: 'x";}<y', fontSize: 2 }).font)).toBe('font-family: "xy"; font-size: 10pt;');
  });
  it('carries bold, italic and underline of the default font', () => {
    expect(fontStyle(prefs({}, { fontFlags: 1 }).font)).toBe('font-family: "Calibri"; font-size: 12pt; font-weight: bold;');
    expect(fontStyle(prefs({}, { fontFlags: 7 }).font)).toBe('font-family: "Calibri"; font-size: 12pt; font-weight: bold; font-style: italic; text-decoration: underline;');
  });
});

describe('notices and the other Settings kept in the browser', () => {
  it('shows a success only with action confirmations on, an error always, and keeps them when asked', () => {
    const on = { actionConfirmations: true, noticesStay: false };
    expect(noticeDuration('Message copied', on)).toBe(4000);
    expect(noticeDuration('Message copied', { ...on, actionConfirmations: false })).toBeNull();
    expect(noticeDuration("Couldn't copy to the folder", { ...on, actionConfirmations: false })).toBe(4000);
    expect(noticeDuration('Message copied', { ...on, noticesStay: true })).toBe(0);
  });
  it('reads the new choices and falls back on bad values', () => {
    const r = readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: '{"pasteFromApps":"text","folderSort":"custom","swipeLeft":"archive","swipeRight":"zap","keytips":true}' }));
    expect([r.pasteFromApps, r.folderSort, r.swipeLeft, r.swipeRight, r.keytips]).toEqual(['text', 'custom', 'archive', DEFAULT_LOCAL_PREFS.swipeRight, true]);
  });
});

describe('calendar prefs', () => {
  afterEach(() => setCalendarPrefs({ weekStart: 0, workDays: [1, 2, 3, 4, 5], workStartMin: 480, workEndMin: 1020, timeScale: 30 }));
  it('come from the working hours and the view settings', () => {
    const p = calendarPrefsOf(
      { daysOfWeek: ['saturday', 'monday', 'tuesday'], startTime: '07:30:00.0000000', endTime: '16:00:00.0000000', timeZone: { name: 'UTC' } },
      { firstDayOfWeek: 'monday', timeScale: 15 },
    );
    expect(p).toEqual({ weekStart: 1, workDays: [1, 2, 6], workStartMin: 450, workEndMin: 960, timeScale: 15, defaultReminderMinutes: 15, defaultMeetingMinutes: 30, showWeekNumbers: false });
    expect(calendarPrefsOf(undefined, undefined)).toEqual({ weekStart: 0, workDays: [1, 2, 3, 4, 5], workStartMin: 480, workEndMin: 1020, timeScale: 30, defaultReminderMinutes: 15, defaultMeetingMinutes: 30, showWeekNumbers: false });
    expect(clockMinutes('25:99', 3)).toBe(3);
  });
  it('change the days the views show', () => {
    setCalendarPrefs(calendarPrefsOf({ daysOfWeek: ['monday', 'saturday'], startTime: '08:00:00', endTime: '17:00:00', timeZone: { name: 'UTC' } }, { firstDayOfWeek: 'monday', timeScale: 30 }));
    expect(WEEK_START).toBe(1);
    expect(WORK_DAYS).toEqual([1, 6]);
    expect(weekdayHeads()[0]).toBe('Monday');
    const week = viewDays('week', new Date(2026, 11, 13)); // a Sunday
    expect(week[0].getDay()).toBe(1);
    expect(week[0].getDate()).toBe(7);
    expect(viewDays('workweek', new Date(2026, 11, 9)).map((d) => d.getDay())).toEqual([1, 6]);
  });
});

describe('rule rows', () => {
  it('round-trip the common conditions and actions, keeping the others', () => {
    const rows = toRows(
      { fromAddresses: [{ emailAddress: { name: 'A', address: 'a@x.com' } }], subjectContains: ['one', 'two'], hasAttachments: true, withinSizeRange: { minimumSize: 1, maximumSize: 9 } },
      { moveToFolder: 'F1', markAsRead: true, stopProcessingRules: true },
    );
    expect(rows.conditions).toEqual([
      { key: 'fromAddresses', text: 'a@x.com' },
      { key: 'subjectContains', text: 'one; two' },
      { key: 'hasAttachments', text: '' },
    ]);
    expect(rows.stop).toBe(true);
    expect(rows.extraConditions).toEqual({ withinSizeRange: { minimumSize: 1, maximumSize: 9 } });
    const back = fromRows(rows);
    expect(back.conditions).toEqual({
      withinSizeRange: { minimumSize: 1, maximumSize: 9 },
      fromAddresses: [{ emailAddress: { name: 'a@x.com', address: 'a@x.com' } }],
      subjectContains: ['one', 'two'],
      hasAttachments: true,
    });
    expect(back.actions).toEqual({ moveToFolder: 'F1', markAsRead: true, stopProcessingRules: true });
  });
  it('drop incomplete rows', () => {
    expect(rowComplete({ key: 'subjectContains', text: ' ; ' }, CONDITIONS)).toBe(false);
    expect(rowComplete({ key: '', text: '' }, CONDITIONS)).toBe(false);
    expect(fromRows({ conditions: [{ key: 'subjectContains', text: '' }], actions: [], stop: false, extraConditions: {}, extraActions: {} })).toEqual({ conditions: {}, actions: {} });
    expect(splitList('a; b,c\n d')).toEqual(['a', 'b', 'c', 'd']);
  });
});

describe('date patterns', () => {
  it('format the samples of the Language and time page', () => {
    const d = new Date(2026, 0, 31, 13, 5);
    expect(formatPattern('M/d/yyyy', d)).toBe('1/31/2026');
    expect(formatPattern('dd.MM.yy', d)).toBe('31.01.26');
    expect(formatPattern('dddd, MMMM d, yyyy', d)).toBe('Saturday, January 31, 2026');
    expect(formatPattern('h:mm tt', d)).toBe('1:05 PM');
    expect(formatPattern('HH:mm', d)).toBe('13:05');
    expect(formatPattern("yyyy'年'M'月'd'日'", d)).toBe('2026年1月31日');
  });
});

describe('settings dialog', () => {
  it('opens at a named page or the first one', () => {
    expect(resolvePage('mail/rules')).toEqual(['mail', 'rules']);
    expect(resolvePage('mail/nope')).toEqual(['mail', 'messageList']);
    expect(resolvePage('account/storage')).toEqual(['account', 'storage']);
    expect(resolvePage(undefined)).toEqual(['general', 'language']);
  });
  it('has the pages of Outlook on the web in its order', () => {
    const ids = (c: string) => searchPages(c).filter((r) => r.category === c).map((r) => r.page.label);
    expect(ids('account')).toEqual(['Email account', 'Shared with me', 'Automatic replies', 'Signatures', 'Categories', 'Storage']);
    expect(ids('general').slice(0, 5)).toEqual(['Language and time', 'Appearance', 'Notifications', 'Accessibility', 'Distribution groups']);
    expect(ids('mail').slice(0, 3)).toEqual(['Message List', 'Reading Pane', 'Folder pane']);
    expect(searchPages('forwarding').map((r) => r.category)).toEqual(['mail']);
  });
  it('finds pages by name', () => {
    expect(searchPages('junk').map((r) => r.page.id)).toEqual(['junkEmail']);
    expect(searchPages('  ')).toEqual([]);
  });
});

describe('settings api', () => {
  it('sends a rule change with the Outlook blob confirmation and the CSRF token', async () => {
    const calls: { url: string; init?: RequestInit }[] = [];
    const fetch = async (url: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ url: String(url), init });
      if (String(url).endsWith('/session')) return new Response(JSON.stringify({ user: { id: 'u', displayName: 'U', mail: 'u@x' }, csrfToken: 't0k' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      return new Response(JSON.stringify({ id: '7' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    };
    const client = new ApiClient({ fetch: fetch as typeof globalThis.fetch });
    await client.getSession();
    const api = new SettingsApi(client);
    await api.updateRule('7', { isEnabled: false }, true);
    const last = calls[calls.length - 1];
    expect(last.url).toBe('/mail/api/v1/me/mailFolders/inbox/messageRules/7?removeOutlookRuleBlob=true');
    expect(last.init?.method).toBe('PATCH');
    expect(new Headers(last.init?.headers).get('X-CSRF-Token')).toBe('t0k');
  });
});

describe('account pages', () => {
  it('prints sizes as Exchange does', () => {
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1536)).toBe('1.5 KB');
    expect(formatBytes(5 * 1024 * 1024)).toBe('5.0 MB');
    expect(formatBytes(2 * 1024 ** 3)).toBe('2.0 GB');
    expect(formatBytes(250 * 1024 ** 2)).toBe('250 MB');
  });
  it('summarizes the storage against the strictest limit shown', () => {
    const base = { sizeInBytes: 1024 * 1024, issueWarningQuota: null, prohibitSendQuota: null, prohibitSendReceiveQuota: null };
    expect(storageSummary(base)).toContain('no limit');
    expect(storageSummary({ ...base, prohibitSendReceiveQuota: 2 * 1024 ** 3 })).toBe('1.0 MB used of 2.0 GB');
    expect(storageSummary({ ...base, issueWarningQuota: 1024 ** 3 })).toBe('1.0 MB used of 1.0 GB');
  });
  it('names the access of a shared mailbox and the role in a group', () => {
    expect(accessText({ fullAccess: true, sendAs: true, sendOnBehalf: false })).toBe('Full access, Send as');
    expect(accessText({ fullAccess: false, sendAs: false, sendOnBehalf: false })).toBe('Folder access');
    expect(groupRole({ isOwner: true, isMember: true })).toBe('Owner and member');
    expect(groupRole({ isOwner: false, isMember: true })).toBe('Member');
  });
  it('wants a valid address when forwarding is on', () => {
    expect(forwardingProblem({ enabled: false, address: null, keepCopy: false })).toBeUndefined();
    expect(forwardingProblem({ enabled: true, address: '', keepCopy: false })).toMatch(/Enter the address/);
    expect(forwardingProblem({ enabled: true, address: 'nope', keepCopy: false })).toMatch(/valid/);
    expect(forwardingProblem({ enabled: true, address: 'a@b.example', keepCopy: true })).toBeUndefined();
  });
});

describe('new mail notifications', () => {
  const msg = (id: string, at: string, isRead = false): MessageSummary => ({ id, receivedDateTime: at, isRead, isDraft: false, subject: `s${id}`, from: { emailAddress: { name: 'Carol', address: 'c@x.example' } } }) as MessageSummary;
  it('picks the unread messages after the last look, oldest first', () => {
    const list = [msg('3', '2026-12-19T10:03:00Z'), msg('2', '2026-12-19T10:02:00Z', true), msg('1', '2026-12-19T10:01:00Z'), msg('0', '2026-12-19T09:00:00Z')];
    expect(freshMessages(list, Date.parse('2026-12-19T10:00:00Z')).map((m) => m.id)).toEqual(['1', '3']);
    expect(freshMessages(list, Date.parse('2026-12-19T10:03:00Z'))).toEqual([]);
  });
  it('shows the sender and the subject', () => {
    expect(notificationText(msg('1', '2026-12-19T10:01:00Z'))).toEqual({ title: 'Carol', body: 's1' });
    expect(notificationText({ ...msg('1', '2026-12-19T10:01:00Z'), from: null, subject: '' })).toEqual({ title: 'New message', body: '(No subject)' });
  });
});

describe('folder pane preference', () => {
  it('defaults to open and reads a stored choice', () => {
    expect(DEFAULT_LOCAL_PREFS.folderPaneOpen).toBe(true);
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: JSON.stringify({ folderPaneOpen: false }) })).folderPaneOpen).toBe(false);
    expect(readLocalPrefs(memory({ [LOCAL_PREFS_KEY]: JSON.stringify({ folderPaneOpen: 'no' }) })).folderPaneOpen).toBe(true);
  });
});
