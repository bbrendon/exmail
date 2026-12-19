import { describe, expect, it } from 'vitest';
import type { MessageSummary } from '../api/types';
import { newSenders, nextBar, rollupSenders, rollupTitle } from './focusedBar';

const msg = (name: string, isRead = false): MessageSummary => ({ id: name, isRead, from: { emailAddress: { name, address: `${name}@example.net` } } }) as unknown as MessageSummary;

describe('Other info bar', () => {
  it('names the senders of the newest unread messages once each', () => {
    expect(newSenders([msg('Ann'), msg('Ann'), msg('Bo'), msg('Cy', true), msg('Di')], 4)).toEqual(['Ann', 'Bo', 'Di']);
    expect(newSenders([msg('Ann'), msg('Bo')], 1)).toEqual(['Ann']);
    expect(newSenders([], 3)).toEqual([]);
  });
  it('words the rollup row as 365 does', () => {
    expect(rollupTitle(3)).toBe('Other Emails (3)');
    expect(rollupTitle(100)).toBe('Other Emails (99+)');
    expect(rollupSenders(['Ann', 'Bo'])).toBe('Ann; Bo');
  });
  it('shows the bar while the count is above what was seen', () => {
    expect(nextBar(undefined, 3)).toEqual({ base: 3, fresh: 0 });
    expect(nextBar(3, 5)).toEqual({ base: 3, fresh: 2 });
    expect(nextBar(3, 1)).toEqual({ base: 1, fresh: 0 });
  });
});
