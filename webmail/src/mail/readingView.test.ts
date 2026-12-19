import { describe, expect, it } from 'vitest';
import { DEFAULT_READING_VIEW, parseReadingView, stepZoom } from './readingView';

describe('reading view', () => {
  it('falls back to the defaults for anything odd', () => {
    expect(parseReadingView(null)).toEqual(DEFAULT_READING_VIEW);
    expect(parseReadingView('nope')).toEqual(DEFAULT_READING_VIEW);
    expect(parseReadingView('{"zoom":333,"light":"yes"}')).toEqual(DEFAULT_READING_VIEW);
    expect(parseReadingView('{"zoom":150,"light":true}')).toEqual({ zoom: 150, light: true });
  });
  it('steps the zoom within its bounds', () => {
    expect(stepZoom(100, 1)).toBe(110);
    expect(stepZoom(100, -1)).toBe(90);
    expect(stepZoom(200, 1)).toBe(200);
    expect(stepZoom(50, -1)).toBe(50);
    expect(stepZoom(105, -1)).toBe(100);
  });
});
