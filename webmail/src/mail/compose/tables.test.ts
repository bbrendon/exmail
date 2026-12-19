import { describe, expect, it } from 'vitest';
import { MAX_TABLE_COLS, MAX_TABLE_ROWS, tableHtml } from './tables';

const count = (h: string, re: RegExp) => (h.match(re) ?? []).length;

// The editing operations (tableOp, cellOf) need a DOM: they are covered by webmail/tests/e2e/compose-insert.spec.ts.
describe('tableHtml', () => {
  it('builds rows x columns', () => {
    const h = tableHtml(3, 4);
    expect(count(h, /<tr>/g)).toBe(3);
    expect(count(h, /<td /g)).toBe(12);
    expect(h.endsWith('<div><br></div>')).toBe(true);
  });
  it('bounds the size and survives garbage', () => {
    const big = tableHtml(9999, 9999);
    expect(count(big, /<tr>/g)).toBe(MAX_TABLE_ROWS);
    expect(count(big, /<td /g)).toBe(MAX_TABLE_ROWS * MAX_TABLE_COLS);
    expect(count(tableHtml(Number.NaN, -3), /<td /g)).toBe(1);
  });
});
