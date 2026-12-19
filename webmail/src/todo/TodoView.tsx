// To Do (analysis/95-webmail.md §7.19): the left pane (Important, Planned, All tasks, Flagged email, Tasks, the user's
// lists), the tasks of the chosen list with an add-task row and completion circles, and the details of the selected task.
// Tasks are Exchange tasks (the Tasks folder and its subfolders); GET /me/todo/... of crates/ex-webmail/src/tasks.rs.

import { Button, Input, MessageBar, MessageBarBody, Select, Spinner, Text, Textarea, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import {
  Add20Regular,
  ArrowRepeatAll20Regular,
  CalendarLtr20Regular,
  CheckmarkCircle20Filled,
  Circle20Regular,
  Delete20Regular,
  Edit20Regular,
  Flag20Regular,
  Star20Filled,
  Star20Regular,
  TaskListSquareLtr20Regular,
  ChevronDown20Regular,
  ChevronRight20Regular,
  Alert20Regular,
  Dismiss20Regular,
} from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { useApi } from '../api/context';
import { useDebouncedLiveEvents } from '../api/live';
import type { User } from '../api/types';
import { ChoiceDialog } from '../calendar/ChoiceDialog';
import { useShellSearch } from '../shell/search';
import { owa } from '../theme';
import {
  FLAGGED,
  MAX_TITLE,
  SMART_LISTS,
  TodoApi,
  dayInput,
  dueDay,
  dueText,
  inView,
  isDone,
  isOverdue,
  split,
  ymd,
  type TaskInput,
  type TodoList,
  type TodoTask,
} from './api';

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', minHeight: 0, minWidth: 0 },
  nav: { width: '260px', flexShrink: 0, padding: '8px 4px 0 12px', overflowY: 'auto', boxSizing: 'border-box', display: 'flex', flexDirection: 'column', gap: '2px' },
  navTitle: { fontWeight: tokens.fontWeightSemibold, padding: '6px 8px' },
  navItem: {
    display: 'flex',
    alignItems: 'center',
    gap: '10px',
    width: '100%',
    height: '36px',
    padding: '0 8px',
    border: 'none',
    borderRadius: tokens.borderRadiusMedium,
    background: 'none',
    color: tokens.colorNeutralForeground1,
    fontSize: tokens.fontSizeBase300,
    fontFamily: 'inherit',
    cursor: 'pointer',
    textAlign: 'left',
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  navSelected: { backgroundColor: owa('rowSelected'), fontWeight: tokens.fontWeightSemibold, ':hover': { backgroundColor: owa('rowSelected') } },
  navName: { flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  count: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  sep: { height: '1px', backgroundColor: tokens.colorNeutralStroke2, margin: '6px 8px' },
  newList: { padding: '4px 4px' },
  main: {
    flex: 1,
    minWidth: 0,
    margin: '8px 0 0 5px',
    display: 'flex',
    flexDirection: 'column',
    minHeight: 0,
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    overflow: 'hidden',
  },
  head: { display: 'flex', alignItems: 'center', gap: '8px', padding: '16px 20px 8px', flexShrink: 0 },
  headTitle: { flex: 1, fontSize: tokens.fontSizeHero700, lineHeight: tokens.lineHeightHero700, fontWeight: tokens.fontWeightSemibold, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  add: { display: 'flex', alignItems: 'center', gap: '8px', margin: '4px 16px 8px', padding: '0 8px', height: '44px', borderRadius: tokens.borderRadiusMedium, backgroundColor: tokens.colorNeutralBackground3, flexShrink: 0 },
  addInput: { flex: 1, border: 'none', background: 'transparent', outline: 'none', fontFamily: 'inherit', fontSize: tokens.fontSizeBase300, color: tokens.colorNeutralForeground1, minWidth: 0 },
  rows: { flex: 1, overflowY: 'auto', listStyle: 'none', margin: 0, padding: '0 12px 12px' },
  row: {
    display: 'flex',
    alignItems: 'center',
    gap: '8px',
    minHeight: '52px',
    padding: '4px 8px',
    marginBottom: '2px',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: tokens.colorNeutralBackground2,
    cursor: 'pointer',
    ':hover': { backgroundColor: owa('rowHover') },
  },
  rowSelected: { backgroundColor: owa('rowSelected'), ':hover': { backgroundColor: owa('rowSelected') } },
  lines: { flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' },
  title: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  titleDone: { textDecorationLine: 'line-through', color: tokens.colorNeutralForeground3 },
  sub: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, display: 'flex', gap: '8px', alignItems: 'center' },
  overdue: { color: tokens.colorPaletteRedForeground1 },
  circle: { border: 'none', background: 'none', padding: '4px', cursor: 'pointer', display: 'inline-flex', color: tokens.colorNeutralForeground2, ':hover': { color: tokens.colorBrandForeground1 } },
  circleDone: { color: tokens.colorBrandForeground1 },
  star: { border: 'none', background: 'none', padding: '4px', cursor: 'pointer', display: 'inline-flex', color: tokens.colorNeutralForeground3, ':hover': { color: tokens.colorNeutralForeground1 } },
  starOn: { color: tokens.colorBrandForeground1 },
  sectionBtn: { display: 'flex', alignItems: 'center', gap: '6px', border: 'none', background: 'none', padding: '10px 8px 6px', cursor: 'pointer', fontFamily: 'inherit', fontSize: tokens.fontSizeBase300, fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground1 },
  empty: { padding: '32px 16px', textAlign: 'center', color: tokens.colorNeutralForeground3 },
  details: { width: '360px', flexShrink: 0, margin: '8px 8px 0 8px', display: 'flex', flexDirection: 'column', gap: '12px', padding: '16px', boxSizing: 'border-box', overflowY: 'auto', borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`, backgroundColor: tokens.colorNeutralBackground1 },
  detailsHead: { display: 'flex', alignItems: 'center', gap: '8px' },
  field: { display: 'flex', alignItems: 'center', gap: '10px' },
  fieldBody: { flex: 1, minWidth: 0 },
  foot: { marginTop: 'auto', display: 'flex', alignItems: 'center', gap: '8px', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  grow: { flex: 1 },
});

/** The view (`important`, `planned`, `all`, `flagged`, `tasks` or a list id) and the selected task of `/todo/{view}/{task}`. */
export function parsePath(pathname: string): { view: string; task: string | null } {
  const [, , view, task] = pathname.split('/').map((s) => decodeURIComponent(s));
  return { view: view || 'tasks', task: task || null };
}

export function TodoView({ user }: { user: User }) {
  void user;
  const styles = useStyles();
  const api = useApi();
  const todo = useMemo(() => new TodoApi(api), [api]);
  const navigate = useNavigate();
  const { view, task: taskId } = parsePath(useLocation().pathname);
  const { query } = useShellSearch();
  const [lists, setLists] = useState<TodoList[] | null>(null);
  const [tasks, setTasks] = useState<TodoTask[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showDone, setShowDone] = useState(false);
  const [newList, setNewList] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [draft, setDraft] = useState('');
  const addRef = useRef<HTMLInputElement>(null);

  const defaultList = lists?.find((l) => l.wellknownListName === 'defaultList');
  const userLists = lists?.filter((l) => l.wellknownListName === 'none') ?? [];
  const current = lists?.find((l) => l.id === view || (view === 'tasks' && l.wellknownListName === 'defaultList'));
  const smart = SMART_LISTS.find((s) => s.key === view);
  const title = smart?.name ?? (view === FLAGGED ? 'Flagged email' : (current?.displayName ?? 'Tasks'));
  const fail = useCallback((e: unknown) => setError(e instanceof Error ? e.message : 'Something went wrong.'), []);

  const loadLists = useCallback(() => todo.lists().then(setLists, fail), [todo, fail]);
  // A load whose answer was fetched before a later load started, or before a local change finished, may be out of date
  // (it could miss a task just added, or list it a second time next to the optimistic row): it is dropped and redone.
  const loadSeq = useRef(0);
  const mutations = useRef(0);
  const loadTasks = useCallback(async () => {
    const seq = ++loadSeq.current;
    const muts = mutations.current;
    try {
      const t = smart ? await todo.allTasks() : view === FLAGGED ? await todo.tasks(FLAGGED) : await todo.tasks(view);
      if (seq !== loadSeq.current) return;
      if (muts !== mutations.current) return void loadTasks();
      setTasks(smart ? inView(smart.key, t) : t);
      setError(null);
    } catch (e) {
      if (seq !== loadSeq.current) return;
      fail(e);
      setTasks([]);
    }
  }, [todo, view, smart, fail]);

  useEffect(() => void loadLists(), [loadLists]);
  useEffect(() => {
    setTasks(null);
    void loadTasks();
  }, [loadTasks]);
  useDebouncedLiveEvents(() => {
    void loadLists();
    void loadTasks();
  });

  const text = query.trim().toLowerCase();
  const shown = useMemo(() => (tasks ?? []).filter((t) => !text || t.title.toLowerCase().includes(text)), [tasks, text]);
  const { open, done } = useMemo(() => split(shown, view), [shown, view]);
  const selected = taskId ? (tasks ?? []).find((t) => t.id === taskId) : undefined;
  const listName = (t: TodoTask) => (t.listId === FLAGGED ? 'Flagged email' : (lists?.find((l) => l.id === t.listId)?.displayName ?? ''));

  const go = (v: string, t?: string) => navigate(`/todo/${encodeURIComponent(v)}${t ? `/${encodeURIComponent(t)}` : ''}`);
  const replace = (t: TodoTask) => setTasks((all) => (all ?? []).map((x) => (x.id === t.id && x.listId === t.listId ? t : x)));
  const change = async (t: TodoTask, patch: TaskInput) => {
    try {
      const n = await todo.update(t, patch);
      mutations.current++;
      replace({ ...n, listId: t.listId });
      void loadLists();
      // A recurring task that was completed has advanced: its completed copy is new.
      if (patch.status === 'completed' && t.isRecurring) void loadTasks();
    } catch (e) {
      fail(e);
    }
  };
  const toggleDone = (t: TodoTask) => change(t, { status: isDone(t) ? 'notStarted' : 'completed' });
  const toggleImportant = (t: TodoTask) => change(t, { importance: t.importance === 'high' ? 'normal' : 'high' });
  const remove = async (t: TodoTask) => {
    try {
      await todo.remove(t);
      mutations.current++;
      setTasks((all) => (all ?? []).filter((x) => !(x.id === t.id && x.listId === t.listId)));
      if (taskId === t.id) go(view);
      void loadLists();
    } catch (e) {
      fail(e);
    }
  };

  const addTask = async () => {
    const t = draft.trim();
    if (!t || view === FLAGGED) return;
    const input: TaskInput = { title: t.slice(0, MAX_TITLE) };
    if (view === 'important') input.importance = 'high';
    if (view === 'planned') input.dueDateTime = dayInput(ymd(new Date()));
    const list = smart || view === 'tasks' ? (defaultList?.id ?? 'tasks') : view;
    // Clear the box before the request: what is typed while it runs is the next task and must not be wiped when it ends.
    setDraft('');
    try {
      const n = await todo.create(list, input);
      mutations.current++;
      setTasks((all) => [n, ...(all ?? []).filter((x) => !(x.id === n.id && x.listId === n.listId))]);
      void loadLists();
    } catch (e) {
      setDraft((d) => d || t);
      fail(e);
    }
  };

  const submitNewList = async () => {
    const name = (newList ?? '').trim();
    setNewList(null);
    if (!name) return;
    try {
      const l = await todo.createList(name);
      await loadLists();
      go(l.id);
    } catch (e) {
      fail(e);
    }
  };
  const submitRename = async () => {
    const name = (renaming ?? '').trim();
    setRenaming(null);
    if (!name || !current || name === current.displayName) return;
    try {
      await todo.renameList(current.id, name);
      await loadLists();
    } catch (e) {
      fail(e);
    }
  };
  const deleteList = async () => {
    setConfirmDelete(false);
    if (!current) return;
    try {
      await todo.deleteList(current.id);
      await loadLists();
      go('tasks');
    } catch (e) {
      fail(e);
    }
  };

  const navButton = (key: string, name: string, icon: React.ReactNode, count?: number) => (
    <button key={key} type="button" className={mergeClasses(styles.navItem, view === key && styles.navSelected)} aria-current={view === key ? 'page' : undefined} onClick={() => go(key)}>
      {icon}
      <span className={styles.navName}>{name}</span>
      {count ? <span className={styles.count}>{count}</span> : null}
    </button>
  );
  const icons: Record<string, React.ReactNode> = {
    important: <Star20Regular />,
    planned: <CalendarLtr20Regular />,
    all: <TaskListSquareLtr20Regular />,
  };
  const flaggedList = lists?.find((l) => l.id === FLAGGED);

  const row = (t: TodoTask) => {
    const day = dueDay(t);
    return (
      <li key={`${t.listId}/${t.id}`} className={mergeClasses(styles.row, t.id === taskId && styles.rowSelected)} onClick={() => go(view, t.id)} data-testid="todo-row">
        <button type="button" className={mergeClasses(styles.circle, isDone(t) && styles.circleDone)} aria-label={isDone(t) ? `Mark ${t.title} as not completed` : `Mark ${t.title} as completed`} onClick={(e) => { e.stopPropagation(); void toggleDone(t); }}>
          {isDone(t) ? <CheckmarkCircle20Filled /> : <Circle20Regular />}
        </button>
        <div className={styles.lines}>
          <Text className={mergeClasses(styles.title, isDone(t) && styles.titleDone)}>{t.title}</Text>
          <span className={styles.sub}>
            {(smart || t.listId === FLAGGED) && <span>{listName(t)}</span>}
            {day && <span className={mergeClasses(isOverdue(t) && styles.overdue)}>{dueText(day)}</span>}
            {t.repeat && <ArrowRepeatAll20Regular aria-label="Repeats" />}
            {t.isReminderOn && <Alert20Regular aria-label="Reminder" />}
          </span>
        </div>
        {t.listId !== FLAGGED && (
          <button type="button" className={mergeClasses(styles.star, t.importance === 'high' && styles.starOn)} aria-label={t.importance === 'high' ? 'Remove importance' : 'Mark as important'} aria-pressed={t.importance === 'high'} onClick={(e) => { e.stopPropagation(); void toggleImportant(t); }}>
            {t.importance === 'high' ? <Star20Filled /> : <Star20Regular />}
          </button>
        )}
      </li>
    );
  };

  return (
    <div className={styles.root}>
      <nav className={styles.nav} aria-label="To Do lists">
        <Text className={styles.navTitle}>To Do</Text>
        {SMART_LISTS.map((s) => navButton(s.key, s.name, icons[s.key]))}
        {navButton(FLAGGED, 'Flagged email', <Flag20Regular />, flaggedList?.openTaskCount)}
        <div className={styles.sep} />
        {defaultList && navButton('tasks', defaultList.displayName, <TaskListSquareLtr20Regular />, defaultList.openTaskCount)}
        {userLists.map((l) => navButton(l.id, l.displayName, <TaskListSquareLtr20Regular />, l.openTaskCount))}
        <div className={styles.newList}>
          {newList === null ? (
            <Button appearance="subtle" icon={<Add20Regular />} onClick={() => setNewList('')}>
              New list
            </Button>
          ) : (
            <Input autoFocus aria-label="List name" placeholder="Untitled list" value={newList} maxLength={255} onChange={(_, d) => setNewList(d.value)} onBlur={() => void submitNewList()} onKeyDown={(e) => { if (e.key === 'Enter') void submitNewList(); if (e.key === 'Escape') setNewList(null); }} />
          )}
        </div>
      </nav>
      <section className={styles.main} aria-label={title}>
        <div className={styles.head}>
          {renaming !== null ? (
            <Input autoFocus aria-label="List name" value={renaming} maxLength={255} className={styles.grow} onChange={(_, d) => setRenaming(d.value)} onBlur={() => void submitRename()} onKeyDown={(e) => { if (e.key === 'Enter') void submitRename(); if (e.key === 'Escape') setRenaming(null); }} />
          ) : (
            <h1 className={styles.headTitle}>{title}</h1>
          )}
          {current && current.wellknownListName === 'none' && !smart && view !== FLAGGED && (
            <>
              <Button appearance="subtle" icon={<Edit20Regular />} aria-label="Rename list" onClick={() => setRenaming(current.displayName)} />
              <Button appearance="subtle" icon={<Delete20Regular />} aria-label="Delete list" onClick={() => setConfirmDelete(true)} />
            </>
          )}
        </div>
        {error && (
          <MessageBar intent="error">
            <MessageBarBody>{error}</MessageBarBody>
          </MessageBar>
        )}
        {view !== FLAGGED && (
          <div className={styles.add}>
            <Add20Regular />
            <input ref={addRef} className={styles.addInput} aria-label="Add a task" placeholder="Add a task" value={draft} maxLength={MAX_TITLE} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => { if (e.key === 'Enter') void addTask(); }} />
          </div>
        )}
        {tasks === null ? (
          <Spinner label="Loading..." />
        ) : (
          <ul className={styles.rows} aria-label="Tasks">
            {open.map(row)}
            {open.length === 0 && done.length === 0 && <li className={styles.empty}>{text ? 'No tasks match your search.' : view === FLAGGED ? 'Flag an email and it shows up here.' : 'Nothing to do. Add a task above.'}</li>}
            {done.length > 0 && (
              <li style={{ listStyle: 'none' }}>
                <button type="button" className={styles.sectionBtn} aria-expanded={showDone} onClick={() => setShowDone(!showDone)}>
                  {showDone ? <ChevronDown20Regular /> : <ChevronRight20Regular />}
                  Completed <span className={styles.count}>{done.length}</span>
                </button>
              </li>
            )}
            {showDone && done.map(row)}
          </ul>
        )}
      </section>
      {selected && (
        <Details key={`${selected.listId}/${selected.id}`} task={selected} listName={listName(selected)} onChange={(p) => void change(selected, p)} onToggleDone={() => void toggleDone(selected)} onDelete={() => void remove(selected)} onClose={() => go(view)} onOpenMail={(folder) => navigate(`/folder/${folder}`)} />
      )}
      {confirmDelete && (
        <ChoiceDialog
          title={`Delete "${current?.displayName ?? ''}"?`}
          text="The list and its tasks move to Deleted Items."
          confirm="Delete list"
          onConfirm={() => void deleteList()}
          onCancel={() => setConfirmDelete(false)}
        />
      )}
    </div>
  );
}

interface DetailsProps {
  task: TodoTask;
  listName: string;
  onChange: (p: TaskInput) => void;
  onToggleDone: () => void;
  onDelete: () => void;
  onClose: () => void;
  onOpenMail: (folderId: string) => void;
}

function Details({ task, listName, onChange, onToggleDone, onDelete, onClose, onOpenMail }: DetailsProps) {
  const styles = useStyles();
  const flagged = task.listId === FLAGGED;
  const [title, setTitle] = useState(task.title);
  const [notes, setNotes] = useState(task.body.content);
  const day = dueDay(task) ?? '';
  const reminderDay = task.reminderDateTime?.dateTime.slice(0, 10) ?? '';
  return (
    <aside className={styles.details} aria-label="Task details">
      <div className={styles.detailsHead}>
        <button type="button" className={mergeClasses(styles.circle, isDone(task) && styles.circleDone)} aria-label={isDone(task) ? 'Mark as not completed' : 'Mark as completed'} onClick={onToggleDone}>
          {isDone(task) ? <CheckmarkCircle20Filled /> : <Circle20Regular />}
        </button>
        <Input className={styles.grow} appearance="underline" aria-label="Task title" value={title} maxLength={MAX_TITLE} readOnly={flagged} onChange={(_, d) => setTitle(d.value)} onBlur={() => { const t = title.trim(); if (!flagged && t && t !== task.title) onChange({ title: t }); else setTitle(task.title); }} />
        {!flagged && (
          <button type="button" className={mergeClasses(styles.star, task.importance === 'high' && styles.starOn)} aria-label={task.importance === 'high' ? 'Remove importance' : 'Mark as important'} aria-pressed={task.importance === 'high'} onClick={() => onChange({ importance: task.importance === 'high' ? 'normal' : 'high' })}>
            {task.importance === 'high' ? <Star20Filled /> : <Star20Regular />}
          </button>
        )}
        <Button appearance="subtle" icon={<Dismiss20Regular />} aria-label="Close details" onClick={onClose} />
      </div>
      {flagged ? (
        <>
          <Text>This task is a flagged message. Completing it marks the flag complete; deleting it clears the flag.</Text>
          {task.linkedResources?.[0] && (
            <Button appearance="outline" onClick={() => onOpenMail(task.linkedResources![0].parentFolderId)}>
              Open in Mail
            </Button>
          )}
        </>
      ) : (
        <>
          <div className={styles.field}>
            <CalendarLtr20Regular />
            <label className={styles.fieldBody}>
              <Text size={200} block>Due date</Text>
              <Input type="date" aria-label="Due date" value={day} onChange={(_, d) => onChange({ dueDateTime: d.value ? dayInput(d.value) : null })} />
            </label>
          </div>
          <div className={styles.field}>
            <Alert20Regular />
            <label className={styles.fieldBody}>
              <Text size={200} block>Remind me</Text>
              <Input type="date" aria-label="Remind me" value={task.isReminderOn ? reminderDay : ''} onChange={(_, d) => onChange(d.value ? { reminderDateTime: dayInput(d.value), isReminderOn: true } : { isReminderOn: false })} />
            </label>
          </div>
          <div className={styles.field}>
            <ArrowRepeatAll20Regular />
            <label className={styles.fieldBody}>
              <Text size={200} block>Repeat</Text>
              <Select aria-label="Repeat" value={task.repeat ?? 'none'} disabled={!day && !task.repeat} onChange={(_, d) => onChange({ repeat: d.value === 'none' ? null : (d.value as 'daily') })}>
                <option value="none">Doesn&apos;t repeat</option>
                <option value="daily">Daily</option>
                <option value="weekly">Weekly</option>
                <option value="monthly">Monthly</option>
                <option value="yearly">Yearly</option>
                {task.repeat === 'custom' && <option value="custom">Custom</option>}
              </Select>
            </label>
          </div>
          <Textarea aria-label="Notes" placeholder="Add a note" rows={6} resize="vertical" value={notes} onChange={(_, d) => setNotes(d.value)} onBlur={() => notes !== task.body.content && onChange({ body: { content: notes, contentType: 'text' } })} />
        </>
      )}
      <div className={styles.foot}>
        <span className={styles.grow}>
          {listName ? `${listName} · ` : ''}Created {new Date(task.createdDateTime).toLocaleDateString()}
        </span>
        <Button appearance="subtle" icon={<Delete20Regular />} aria-label={flagged ? 'Clear flag' : 'Delete task'} onClick={onDelete} />
      </div>
    </aside>
  );
}
