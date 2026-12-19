import { describe, expect, it } from 'vitest';
import { pushUndo } from './undo';

describe('undo stack', () => {
  it('keeps the newest ten', () => {
    let s: ReturnType<typeof pushUndo> = [];
    for (let i = 0; i < 12; i++) s = pushUndo(s, { label: `a${i}`, run: async () => undefined });
    expect(s).toHaveLength(10);
    expect(s[0].label).toBe('a2');
    expect(s[9].label).toBe('a11');
  });
});
