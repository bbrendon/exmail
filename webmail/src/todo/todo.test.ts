import { describe, expect, it } from 'vitest';
import { dueText, inView, isOverdue, split, ymd, type TodoTask } from './api';

const task = (o: Partial<TodoTask> & { id: string }): TodoTask => ({
  listId: '1',
  title: `t${o.id}`,
  body: { content: '', contentType: 'text' },
  importance: 'normal',
  status: 'notStarted',
  isReminderOn: false,
  categories: [],
  createdDateTime: `2026-12-0${o.id}T00:00:00Z`,
  isRecurring: false,
  repeat: null,
  ...o,
});

describe('smart lists', () => {
  const tasks = [task({ id: '1', importance: 'high' }), task({ id: '2', dueDateTime: { dateTime: '2026-12-20T00:00:00.0000000', timeZone: 'UTC' } }), task({ id: '3' })];
  it('picks the important and the planned ones', () => {
    expect(inView('important', tasks).map((t) => t.id)).toEqual(['1']);
    expect(inView('planned', tasks).map((t) => t.id)).toEqual(['2']);
    expect(inView('all', tasks)).toHaveLength(3);
  });
  it('puts completed tasks apart, newest first, and open ones newest first', () => {
    const s = split([task({ id: '1' }), task({ id: '2' }), task({ id: '3', status: 'completed', completedDateTime: { dateTime: '2026-12-10T00:00:00', timeZone: 'UTC' } }), task({ id: '4', status: 'completed', completedDateTime: { dateTime: '2026-12-11T00:00:00', timeZone: 'UTC' } })], 'all');
    expect(s.open.map((t) => t.id)).toEqual(['2', '1']);
    expect(s.done.map((t) => t.id)).toEqual(['4', '3']);
  });
  it('orders Planned by due date', () => {
    const due = (d: string) => ({ dateTime: `${d}T00:00:00`, timeZone: 'UTC' });
    const s = split([task({ id: '1', dueDateTime: due('2026-12-25') }), task({ id: '2', dueDateTime: due('2026-12-21') })], 'planned');
    expect(s.open.map((t) => t.id)).toEqual(['2', '1']);
  });
});

describe('dates', () => {
  const today = new Date(2026, 11, 19);
  it('names the days around today', () => {
    expect(dueText('2026-12-19', today)).toBe('Today');
    expect(dueText('2026-12-20', today)).toBe('Tomorrow');
    expect(dueText('2026-12-18', today)).toBe('Yesterday');
    expect(dueText('2026-12-25', today)).toMatch(/Dec/);
    expect(dueText('2027-01-04', today)).toMatch(/2027/);
  });
  it('knows an overdue task', () => {
    const t = task({ id: '1', dueDateTime: { dateTime: '2026-12-18T00:00:00', timeZone: 'UTC' } });
    expect(isOverdue(t, today)).toBe(true);
    expect(isOverdue({ ...t, status: 'completed' }, today)).toBe(false);
    expect(ymd(today)).toBe('2026-12-19');
  });
});
