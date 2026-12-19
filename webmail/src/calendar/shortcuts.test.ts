import { describe, expect, it } from 'vitest';
import { calendarShortcut, type KeyLike } from './shortcuts';

const k = (key: string, mods: Partial<KeyLike> = {}, code = ''): KeyLike => ({ key, code, shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, ...mods });

describe('calendar shortcuts (Outlook scheme)', () => {
  it('maps the keys', () => {
    expect(calendarShortcut(k('n'))).toEqual({ type: 'new' });
    expect(calendarShortcut(k('Delete'))).toEqual({ type: 'delete' });
    // Alt+Shift+Y gives other characters on some layouts: matched by code.
    expect(calendarShortcut(k('Í', { altKey: true, shiftKey: true }, 'KeyY'))).toEqual({ type: 'today' });
    expect(calendarShortcut(k('!', { altKey: true, shiftKey: true }, 'Digit1'))).toEqual({ type: 'view', kind: 'day' });
    expect(calendarShortcut(k('@', { altKey: true, shiftKey: true }, 'Digit2'))).toEqual({ type: 'view', kind: 'workweek' });
    expect(calendarShortcut(k('#', { altKey: true, shiftKey: true }, 'Digit3'))).toEqual({ type: 'view', kind: 'week' });
    expect(calendarShortcut(k('$', { altKey: true, shiftKey: true }, 'Digit4'))).toEqual({ type: 'view', kind: 'month' });
    expect(calendarShortcut(k('ArrowRight', { shiftKey: true }))).toEqual({ type: 'step', unit: 'period', dir: 1 });
    expect(calendarShortcut(k('ArrowLeft', { ctrlKey: true, altKey: true }))).toEqual({ type: 'step', unit: 'day', dir: -1 });
    expect(calendarShortcut(k('ArrowDown', { altKey: true }))).toEqual({ type: 'step', unit: 'week', dir: 1 });
    expect(calendarShortcut(k('PageUp', { altKey: true }))).toEqual({ type: 'step', unit: 'month', dir: -1 });
  });

  it('leaves other keys and the shell shortcuts alone', () => {
    expect(calendarShortcut(k('n', { ctrlKey: true }))).toBeNull();
    expect(calendarShortcut(k('2', { ctrlKey: true, altKey: true }, 'Digit2'))).toBeNull();
    expect(calendarShortcut(k('ArrowLeft'))).toBeNull();
    expect(calendarShortcut(k('x'))).toBeNull();
  });
});
