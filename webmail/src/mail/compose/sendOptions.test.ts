import { describe, expect, it } from 'vitest';
import { asksForReceipt } from '../ReadReceiptBar';
import { cellsOf } from '../ClassicRibbon';
import { tabLabel } from './DraftTabs';
import { schedulePresets } from './Compose';
import type { Command } from '../MailRibbon';

describe('read receipt bar', () => {
  it('asks only under the "ask" option for a message with a pending receipt', () => {
    expect(asksForReceipt({ readReceiptPending: true, isReadReceiptRequested: true }, 'ask')).toBe(true);
    expect(asksForReceipt({ readReceiptPending: true, isReadReceiptRequested: true }, 'always')).toBe(false);
    expect(asksForReceipt({ readReceiptPending: true, isReadReceiptRequested: true }, 'never')).toBe(false);
    expect(asksForReceipt({ readReceiptPending: false, isReadReceiptRequested: true }, 'ask')).toBe(false);
    expect(asksForReceipt({ isReadReceiptRequested: true }, 'ask')).toBe(false);
  });
});

describe('draft tabs', () => {
  it('labels like Outlook', () => {
    expect(tabLabel('Plans')).toBe('Draft: Plans');
    expect(tabLabel('  ')).toBe('Draft: (No subject)');
  });
});

describe('schedule send', () => {
  it('offers tomorrow morning, tomorrow afternoon and the next Monday', () => {
    const wed = new Date(2026, 11, 16, 15, 30); // Wednesday
    const p = schedulePresets(wed);
    expect(p.map((x) => [x.label, x.at.getDate(), x.at.getHours(), x.at.getDay()])).toEqual([
      ['Tomorrow morning', 17, 8, 4],
      ['Tomorrow afternoon', 17, 13, 4],
      ['Monday morning', 21, 8, 1],
    ]);
    // On a Monday the next Monday is a week away.
    expect(schedulePresets(new Date(2026, 11, 14, 9, 0))[2].at.getDate()).toBe(21);
  });
});

describe('classic ribbon cells', () => {
  const c = (id: string, large = false): Command => ({ id, group: 'g', label: id, icon: null as never, large });
  it('puts large commands in their own column and stacks small ones three high', () => {
    const cells = cellsOf([c('a', true), c('b'), c('c'), c('d'), c('e'), c('f', true)], (x) => x.large === true);
    expect(cells.map((x) => (x.kind === 'large' ? x.c.id : x.cs.map((y) => y.id).join('')))).toEqual(['a', 'bcd', 'e', 'f']);
  });
});
