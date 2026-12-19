import { describe, expect, it } from 'vitest';
import { retentionAction, retentionPeriod } from './pages/Retention';

describe('retention policies page', () => {
  it('words the age limit', () => {
    expect(retentionPeriod(0)).toBe('Never');
    expect(retentionPeriod(1)).toBe('1 day');
    expect(retentionPeriod(7)).toBe('7 days');
    expect(retentionPeriod(365)).toBe('1 year');
    expect(retentionPeriod(1825)).toBe('5 years');
    expect(retentionPeriod(180)).toBe('6 months');
  });
  it('words the action', () => {
    expect(retentionAction('PermanentlyDelete')).toBe('Permanently delete');
    expect(retentionAction('MoveToArchive')).toBe('Move to archive');
    expect(retentionAction('None')).toBe('');
  });
});
