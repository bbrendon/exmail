import { describe, expect, it } from 'vitest';
import { dateInput, flagDates, flagPatch, parseDateInput } from './flagDates';
import { rowFormat } from './rowFormat';
import type { MessageSummary } from '../../api/types';
import type { FormatRule } from './types';

const thu = new Date(2026, 11, 17, 10); // Thursday

describe('flag dates', () => {
  it('today and tomorrow', () => {
    expect(dateInput(flagDates('today', thu).due!)).toBe('2026-12-17');
    expect(dateInput(flagDates('tomorrow', thu).start!)).toBe('2026-12-18');
  });
  it('this week starts in two days and is due on the Friday, never before the start', () => {
    const d = flagDates('thisWeek', thu);
    expect(dateInput(d.start!)).toBe('2026-12-19');
    expect(dateInput(d.due!)).toBe('2026-12-19');
    const mon = flagDates('thisWeek', new Date(2026, 11, 14));
    expect(dateInput(mon.start!)).toBe('2026-12-16');
    expect(dateInput(mon.due!)).toBe('2026-12-18');
  });
  it('next week runs Monday to Friday', () => {
    const d = flagDates('nextWeek', thu);
    expect(dateInput(d.start!)).toBe('2026-12-21');
    expect(dateInput(d.due!)).toBe('2026-12-25');
    expect(dateInput(flagDates('nextWeek', new Date(2026, 11, 21)).start!)).toBe('2026-12-28');
  });
  it('no date flags without dates', () => {
    expect(flagPatch(flagDates('noDate', thu))).toEqual({ flagStatus: 'flagged' });
    expect(flagPatch(flagDates('today', thu)).dueDateTime?.timeZone).toBe('UTC');
  });
  it('reads a date input', () => {
    expect(parseDateInput('2026-02-03')?.getDate()).toBe(3);
    expect(parseDateInput('nope')).toBeUndefined();
  });
});

const msg = { subject: 'Invoice 42', isRead: false, hasAttachments: true, importance: 'normal', from: { emailAddress: { name: 'Bob', address: 'bob@x.test' } }, toRecipients: [], flag: { flagStatus: 'notFlagged' } } as unknown as MessageSummary;
const rule = (o: Partial<FormatRule>): FormatRule => ({ id: 'r', name: 'r', enabled: true, color: '#aa0000', ...o });

describe('rowFormat', () => {
  it('colours with the first matching rule', () => {
    expect(rowFormat(msg, [rule({ from: 'alice' }), rule({ subject: 'invoice', color: '#00aa00', bold: true })])).toEqual({ color: '#00aa00', fontWeight: 'bold' });
  });
  it('a rule without conditions, a disabled rule and a bad colour colour nothing', () => {
    expect(rowFormat(msg, [rule({})])).toBeUndefined();
    expect(rowFormat(msg, [rule({ from: 'bob', enabled: false })])).toBeUndefined();
    expect(rowFormat(msg, [rule({ from: 'bob', color: 'red;x' })])).toBeUndefined();
  });
  it('checks the flags of a message', () => {
    expect(rowFormat(msg, [rule({ unread: true, hasAttachments: true })])).toBeDefined();
    expect(rowFormat(msg, [rule({ flagged: true })])).toBeUndefined();
  });
});
