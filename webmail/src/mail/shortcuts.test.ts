import { describe, expect, it } from 'vitest';
import { SHORTCUT_GROUPS, mailShortcut, type KeyLike } from './shortcuts';

const key = (k: string, mods: Partial<KeyLike> = {}): KeyLike => ({ key: k, shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, ...mods });

describe('mail shortcuts', () => {
  it('maps the Outlook scheme', () => {
    expect(mailShortcut(key('n'))).toBe('new');
    expect(mailShortcut(key('r'))).toBe('reply');
    expect(mailShortcut(key('R', { shiftKey: true }))).toBe('replyAll');
    expect(mailShortcut(key('F', { shiftKey: true }))).toBe('forward');
    expect(mailShortcut(key('e'))).toBe('archive');
    expect(mailShortcut(key('Delete'))).toBe('delete');
    expect(mailShortcut(key('q', { ctrlKey: true }))).toBe('read');
    expect(mailShortcut(key('u', { metaKey: true }))).toBe('unread');
    expect(mailShortcut(key('Insert'))).toBe('flag');
    expect(mailShortcut(key('Insert', { shiftKey: true }))).toBe('complete');
    expect(mailShortcut(key('Y', { ctrlKey: true, shiftKey: true }))).toBe('pin');
    expect(mailShortcut(key('Delete', { ctrlKey: true }))).toBe('ignore');
    // 365's shortcut table: Undo last action.
    expect(mailShortcut(key('z', { ctrlKey: true }))).toBe('undo');
    expect(mailShortcut(key('z', { ctrlKey: true, shiftKey: true }))).toBeNull();
    expect(mailShortcut(key('?', { shiftKey: true }))).toBe('help');
  });
  it('leaves other chords alone', () => {
    expect(mailShortcut(key('n', { ctrlKey: true }))).toBeNull();
    expect(mailShortcut(key('r', { ctrlKey: true }))).toBe('reply');
    expect(mailShortcut(key('r', { altKey: true }))).toBeNull();
    expect(mailShortcut(key('Delete', { shiftKey: true }))).toBeNull();
    expect(mailShortcut(key('x'))).toBeNull();
  });
  it('lists every action in the help', () => {
    const text = JSON.stringify(SHORTCUT_GROUPS);
    for (const k of ['Shift+Insert', 'Ctrl+Shift+Y', 'Ctrl+Delete', 'Ctrl+Q', '?']) expect(text).toContain(k);
  });
});
