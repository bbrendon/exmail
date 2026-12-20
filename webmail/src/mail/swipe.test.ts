import { describe, expect, it } from 'vitest';
import { onEdge, swipeCommits, swipeIntent } from './swipe';

// 365 owa.AppBoot module 278846 thresholds {swipe: 3, action: 56, edgeSwipe: 15}.
describe('swipe thresholds', () => {
  it('decides scroll or swipe after the first 3px', () => {
    expect(swipeIntent(2, 3)).toBe('undecided');
    expect(swipeIntent(10, 4)).toBe('swipe');
    expect(swipeIntent(-10, 4)).toBe('swipe');
    expect(swipeIntent(4, 10)).toBe('scroll');
    expect(swipeIntent(5, 5)).toBe('scroll');
  });
  it('commits past 56px towards a side with an action', () => {
    expect(swipeCommits(56, 'delete')).toBe(false);
    expect(swipeCommits(57, 'delete')).toBe(true);
    expect(swipeCommits(-90, 'archive')).toBe(true);
    expect(swipeCommits(90, 'none')).toBe(false);
  });
  it('ignores a touch that starts on a screen edge', () => {
    expect(onEdge(14, 400)).toBe(true);
    expect(onEdge(386, 400)).toBe(true);
    expect(onEdge(15, 400)).toBe(false);
    expect(onEdge(200, 400)).toBe(false);
  });
});
