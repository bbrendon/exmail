// Calendar keyboard shortcuts of the "Outlook" scheme of Outlook on the web (Microsoft's "Keyboard shortcuts for
// Outlook", Calendar, Outlook on the web): N new event; Delete delete the selected event; Alt+Shift+Y today;
// Shift+Left / Right previous / next period; Ctrl+Alt+Left / Right previous / next day; Alt+Up / Down previous /
// next week; Alt+PageUp / PageDown previous / next month; Shift+Alt+1..4 Day / Work week / Week / Month.
// Ctrl+Alt+2 (go to Calendar) is the shell's.

import type { CalendarViewKind } from './dates';

export type CalendarAction =
  | { type: 'new' }
  | { type: 'delete' }
  | { type: 'today' }
  | { type: 'view'; kind: CalendarViewKind }
  | { type: 'step'; unit: 'period' | 'day' | 'week' | 'month'; dir: 1 | -1 };

export interface KeyLike {
  key: string;
  code: string;
  shiftKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
}

const VIEW_BY_DIGIT: Record<string, CalendarViewKind> = { Digit1: 'day', Digit2: 'workweek', Digit3: 'week', Digit4: 'month' };

/** The action of a key press, or null. Letter and digit keys are matched by `code`, so Alt does not change them. */
export function calendarShortcut(e: KeyLike): CalendarAction | null {
  const ctrl = e.ctrlKey || e.metaKey;
  const { shiftKey: shift, altKey: alt } = e;
  if (!ctrl && !alt && !shift && (e.key === 'n' || e.key === 'N')) return { type: 'new' };
  if (!ctrl && !alt && !shift && (e.key === 'Delete' || e.key === 'Backspace')) return { type: 'delete' };
  if (alt && shift && !ctrl && e.code === 'KeyY') return { type: 'today' };
  if (alt && shift && !ctrl && VIEW_BY_DIGIT[e.code]) return { type: 'view', kind: VIEW_BY_DIGIT[e.code] };
  const lr = e.key === 'ArrowLeft' ? -1 : e.key === 'ArrowRight' ? 1 : 0;
  if (lr && shift && !alt && !ctrl) return { type: 'step', unit: 'period', dir: lr };
  if (lr && ctrl && alt && !shift) return { type: 'step', unit: 'day', dir: lr };
  const ud = e.key === 'ArrowUp' ? -1 : e.key === 'ArrowDown' ? 1 : 0;
  if (ud && alt && !ctrl && !shift) return { type: 'step', unit: 'week', dir: ud };
  const pg = e.key === 'PageUp' ? -1 : e.key === 'PageDown' ? 1 : 0;
  if (pg && alt && !ctrl && !shift) return { type: 'step', unit: 'month', dir: pg };
  return null;
}

/** Whether a key press belongs to a text field (shortcuts then do nothing). */
export function isTyping(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el || typeof el.closest !== 'function') return false;
  return !!el.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"], [role="combobox"]');
}
