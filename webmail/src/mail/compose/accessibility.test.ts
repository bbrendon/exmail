import { describe, expect, it } from 'vitest';
import { contrast } from './accessibility';

describe('contrast', () => {
  it('black on white is 21, light grey on white is low', () => {
    expect(contrast('#000000', '#ffffff')).toBeCloseTo(21, 0);
    expect(contrast('rgb(204, 204, 204)', '#fff')!).toBeLessThan(4.5);
    expect(contrast('red', '#fff')).toBeNull();
  });
});
