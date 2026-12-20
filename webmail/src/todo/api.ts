// The To Do calls of /mail/api/v1 (crates/ex-webmail/src/tasks.rs), shaped like Microsoft Graph's todoTaskList and todoTask.
// A list is the Tasks folder or one of its subfolders; "flagged" is the virtual list of flagged messages. Everything here
// that does not call the server (smart lists, grouping, date text) is plain and tested in todo.test.ts.

import type { ApiClient } from '../api/client';

export type TaskStatus = 'notStarted' | 'inProgress' | 'completed' | 'waitingOnOthers' | 'deferred';
export type Repeat = 'daily' | 'weekly' | 'monthly' | 'yearly' | 'custom' | null;

export interface TodoList {
  id: string;
  displayName: string;
  /** `defaultList` (Tasks), `flaggedEmails` or `none`. */
  wellknownListName: 'defaultList' | 'flaggedEmails' | 'none';
  isOwner: boolean;
  openTaskCount: number;
}

export interface DateTimeZone {
  dateTime: string;
  timeZone: string;
}

export interface TodoTask {
  id: string;
  listId: string;
  title: string;
  body: { content: string; contentType: 'text' | 'html' };
  importance: 'low' | 'normal' | 'high';
  status: TaskStatus;
  isReminderOn: boolean;
  categories: string[];
  createdDateTime: string;
  isRecurring: boolean;
  repeat: Repeat;
  dueDateTime?: DateTimeZone;
  startDateTime?: DateTimeZone;
  reminderDateTime?: DateTimeZone;
  completedDateTime?: DateTimeZone;
  /** Flagged email: the message the task stands for. */
  linkedResources?: { externalId: string; displayName: string; parentFolderId: string }[];
}

/** What POST and PATCH take (a null date clears it). */
export interface TaskInput {
  title?: string;
  body?: { content: string; contentType: 'text' };
  importance?: TodoTask['importance'];
  status?: TaskStatus;
  dueDateTime?: DateTimeZone | null;
  reminderDateTime?: DateTimeZone | null;
  isReminderOn?: boolean;
  repeat?: Exclude<Repeat, 'custom'>;  // null: doesn't repeat
}

export const FLAGGED = 'flagged';
/** The server's longest title. */
export const MAX_TITLE = 255;

const enc = encodeURIComponent;

export class TodoApi {
  constructor(private readonly api: ApiClient) {}

  lists(): Promise<TodoList[]> {
    return this.api.collection<TodoList>('/me/todo/lists');
  }

  createList(displayName: string): Promise<TodoList> {
    return this.api.request<TodoList>('/me/todo/lists', { method: 'POST', body: { displayName } });
  }

  renameList(id: string, displayName: string): Promise<TodoList> {
    return this.api.request<TodoList>(`/me/todo/lists/${enc(id)}`, { method: 'PATCH', body: { displayName } });
  }

  deleteList(id: string): Promise<void> {
    return this.api.request<void>(`/me/todo/lists/${enc(id)}`, { method: 'DELETE' });
  }

  /** The tasks of every list (not the flagged messages). */
  allTasks(): Promise<TodoTask[]> {
    return this.api.collection<TodoTask>('/me/todo/tasks');
  }

  tasks(listId: string): Promise<TodoTask[]> {
    return this.api.collection<TodoTask>(`/me/todo/lists/${enc(listId)}/tasks`);
  }

  create(listId: string, input: TaskInput): Promise<TodoTask> {
    return this.api.request<TodoTask>(`/me/todo/lists/${enc(listId)}/tasks`, { method: 'POST', body: input });
  }

  /** Graph `taskFileAttachment` on a task (the message "Create task" attaches; the server holds 8 MiB per attachment). */
  addAttachment(t: Pick<TodoTask, 'id' | 'listId'>, a: { name: string; contentType: string; contentBytes: string }): Promise<{ id: string; name: string }> {
    return this.api.request<{ id: string; name: string }>(`/me/todo/lists/${enc(t.listId)}/tasks/${enc(t.id)}/attachments`, {
      method: 'POST',
      body: { '@odata.type': '#microsoft.graph.taskFileAttachment', ...a },
    });
  }

  update(t: TodoTask, patch: TaskInput): Promise<TodoTask> {
    return this.api.request<TodoTask>(`/me/todo/lists/${enc(t.listId)}/tasks/${enc(t.id)}`, { method: 'PATCH', body: patch });
  }

  remove(t: TodoTask): Promise<void> {
    return this.api.request<void>(`/me/todo/lists/${enc(t.listId)}/tasks/${enc(t.id)}`, { method: 'DELETE' });
  }
}

// ---------------------------------------------------------------------------------------------- views

/** The lists the left pane always has, before the user's own: key, name. */
export const SMART_LISTS = [
  { key: 'important', name: 'Important' },
  { key: 'planned', name: 'Planned' },
  { key: 'all', name: 'All tasks' },
] as const;

export type ViewKey = string;

export const isDone = (t: TodoTask) => t.status === 'completed';

/** `YYYY-MM-DD` of the due date (Exchange keeps task dates as whole days), or null. */
export function dueDay(t: TodoTask): string | null {
  return t.dueDateTime ? t.dueDateTime.dateTime.slice(0, 10) : null;
}

/** The tasks a smart list shows (`important`: high importance; `planned`: has a due date; `all`: every task). */
export function inView(key: ViewKey, tasks: TodoTask[]): TodoTask[] {
  if (key === 'important') return tasks.filter((t) => t.importance === 'high');
  if (key === 'planned') return tasks.filter((t) => dueDay(t) !== null);
  return tasks;
}

/** Open tasks first by due date (undated last), then newest; completed tasks by completion, newest first. */
export function split(tasks: TodoTask[], key: ViewKey): { open: TodoTask[]; done: TodoTask[] } {
  const open = tasks.filter((t) => !isDone(t));
  const done = tasks.filter(isDone);
  const created = (t: TodoTask) => t.createdDateTime;
  if (key === 'planned') open.sort((a, b) => (dueDay(a) ?? '9').localeCompare(dueDay(b) ?? '9') || created(b).localeCompare(created(a)));
  else open.sort((a, b) => created(b).localeCompare(created(a)) || Number(b.id) - Number(a.id));
  done.sort((a, b) => (b.completedDateTime?.dateTime ?? '').localeCompare(a.completedDateTime?.dateTime ?? ''));
  return { open, done };
}

export const ymd = (d: Date) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;

export const dayInput = (day: string): DateTimeZone => ({ dateTime: `${day}T00:00:00`, timeZone: 'UTC' });

/** "Today", "Tomorrow", "Yesterday" or "Mon, Dec 21" (with the year when it is not this year). */
export function dueText(day: string, today: Date = new Date()): string {
  const base = new Date(today.getFullYear(), today.getMonth(), today.getDate());
  const [y, m, d] = day.split('-').map(Number);
  const target = new Date(y, m - 1, d);
  const diff = Math.round((target.getTime() - base.getTime()) / 86_400_000);
  if (diff === 0) return 'Today';
  if (diff === 1) return 'Tomorrow';
  if (diff === -1) return 'Yesterday';
  const opts: Intl.DateTimeFormatOptions = { weekday: 'short', month: 'short', day: 'numeric', ...(y !== base.getFullYear() ? { year: 'numeric' } : {}) };
  return target.toLocaleDateString(undefined, opts);
}

export const isOverdue = (t: TodoTask, today: Date = new Date()) => {
  const d = dueDay(t);
  return !isDone(t) && d !== null && d < ymd(today);
};

export const REPEAT_NAMES: Record<string, string> = { daily: 'Daily', weekly: 'Weekly', monthly: 'Monthly', yearly: 'Yearly', custom: 'Custom' };
