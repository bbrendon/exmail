// Calendar (analysis/95-webmail.md §2.10): the Simplified ribbon (New event; Day / Work week / Week / Month), the
// left pane (mini month, My calendars), the date toolbar (today, previous / next, the range) and the view. Events
// come from calendarView per shown calendar, in the browser's zone, and are reloaded when the server reports a
// change to a calendar folder.

import { Button, MessageBar, MessageBarBody, Spinner, Text, Tooltip, makeStyles, tokens } from '@fluentui/react-components';
import {
  ArrowLeft20Regular,
  ArrowRight20Regular,
  CalendarAdd20Regular,
  CalendarDay20Regular,
  CalendarMonth20Regular,
  CalendarToday20Regular,
  CalendarDay32Regular,
  CalendarEdit32Regular,
  CalendarMonth32Regular,
  CalendarMultiple32Regular,
  CalendarSettings20Regular,
  CalendarSettings32Regular,
  CalendarWorkWeek32Regular,
  Clock32Regular,
  Filter32Regular,
  Print32Regular,
  Share32Regular,
  SplitHorizontal32Regular,
  CalendarWeekNumbers20Regular,
  CalendarWorkWeek20Regular,
  Clock20Regular,
  Filter20Regular,
  Print20Regular,
  Share20Regular,
  SplitHorizontal20Regular,
} from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactElement } from 'react';
import { useApi } from '../api/context';
import { useDebouncedLiveEvents } from '../api/live';
import type { User } from '../api/types';
import { useNarrow } from '../shell/media';
import { AppRibbon } from '../shell/Ribbon';
import type { CGroup, CItem } from '../mail/ClassicRibbon';
import { CalendarApi } from './api';
import { CalendarNav } from './CalendarNav';
import { AddFromDirectoryDialog, CalendarNameDialog, FilterDialog, MessageDialog, ShareDialog } from './CalendarDialogs';
import { ChoiceDialog } from './ChoiceDialog';
import { NO_FILTER, eventMatches, isFiltered, loadFilter, saveFilter, type CalendarFilter } from './filter';
import { sharedEvents } from './shared';
import { useMasterCategories } from '../mail/categories/store';
import { calendarColor, eventColor } from './colors';
import {
  DEFAULT_REMINDER_MINUTES,
  VIEW_KINDS,
  addDays,
  addMonths,
  browserTimeZone,
  defaultNewEventTimes,
  parseLocal,
  rangeLabel,
  startOfDay,
  stepAnchor,
  TIME_SCALE,
  TIME_SCALES,
  timeScaleLabel,
  toLocalText,
  viewDays,
  viewRange,
  type CalendarViewKind,
} from './dates';
import { EventForm } from './EventForm';
import { takeMeetingPrefill } from '../mail/meetingPrefill';
import type { EventDraft } from './eventInput';
import { EventPeek } from './EventPeek';
import { MonthGrid } from './MonthGrid';
import { choiceOf, needsSeriesPrompt, targetId, type SeriesScope } from './recurrence';
import { TimeGrid } from './TimeGrid';
import { ProposeTimeDialog } from './ProposeTimeDialog';
import { SearchResults, type SearchPeriod } from './SearchResults';
import { calendarShortcut, isTyping } from './shortcuts';
import { useShellSearch } from '../shell/search';
import { useCalendarPrefsVersion, useSettings } from '../settings/context';
import type { Calendar, CalendarEvent, EventInput, ResponseAction, SharedCalendar, ShownEvent, ViewEvent } from './types';
import { textToHtml, cleanHtml } from './DescriptionEditor';

const VIEW_KEY = 'wm.calendar.view';
const HIDDEN_KEY = 'wm.calendar.hidden';
const SPLIT_KEY = 'wm.calendar.split';

const VIEW_LABEL: Record<CalendarViewKind, string> = { day: 'Day', workweek: 'Work week', week: 'Week', month: 'Month' };
const VIEW_ICON: Record<CalendarViewKind, ReactElement> = {
  day: <CalendarDay20Regular />,
  workweek: <CalendarWorkWeek20Regular />,
  week: <CalendarWeekNumbers20Regular />,
  month: <CalendarMonth20Regular />,
};
// The Classic ribbon's 32px glyphs.
const VIEW_ICON32: Record<CalendarViewKind, ReactElement> = {
  day: <CalendarDay32Regular />,
  workweek: <CalendarWorkWeek32Regular />,
  week: <CalendarMultiple32Regular />,
  month: <CalendarMonth32Regular />,
};

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', flexDirection: 'column', minWidth: 0, minHeight: 0 },
  panes: { flex: 1, display: 'flex', minHeight: 0, minWidth: 0 },
  main: {
    flex: 1,
    minWidth: 0,
    display: 'flex',
    flexDirection: 'column',
    margin: '8px 8px 0 8px',
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    overflow: 'hidden',
  },
  toolbar: { height: '48px', flexShrink: 0, display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalXS, padding: '0 8px' },
  range: { fontSize: tokens.fontSizeBase500, fontWeight: tokens.fontWeightSemibold, margin: '0 8px 0 4px' },
  spacer: { flex: 1 },
  split: { flex: 1, minHeight: 0, display: 'flex', minWidth: 0, overflowX: 'auto' },
  splitCol: { flex: '1 1 0', minWidth: '260px', minHeight: 0, display: 'flex', flexDirection: 'column', borderRight: `1px solid ${tokens.colorNeutralStroke2}` },
  splitHead: { height: '32px', flexShrink: 0, display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '0 12px', fontWeight: tokens.fontWeightSemibold },
  swatch: { width: '10px', height: '10px', borderRadius: '2px' },
});

function loadView(): CalendarViewKind {
  const v = globalThis.localStorage?.getItem(VIEW_KEY);
  return VIEW_KINDS.includes(v as CalendarViewKind) ? (v as CalendarViewKind) : 'week';
}

function loadHidden(): Set<string> {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(HIDDEN_KEY) ?? '[]');
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
  } catch {
    return new Set();
  }
}

/** The text of an HTML body (for the description field). */
export function bodyText(body: CalendarEvent['body'] | undefined): string {
  if (!body?.content) return '';
  if (body.contentType !== 'html') return body.content;
  const doc = new DOMParser().parseFromString(body.content, 'text/html');
  doc.querySelectorAll('br').forEach((b) => b.replaceWith('\n'));
  doc.querySelectorAll('p, div, li, tr').forEach((b) => b.append('\n'));
  return (doc.body.textContent ?? '').replace(/\n{3,}/g, '\n\n').trim();
}

type Pending =
  | { kind: 'edit' | 'delete' | 'respond'; shown: ShownEvent; action?: ResponseAction; send?: boolean; proposed?: { start: Date; end: Date }; comment?: string }
  | null;

/** A dialog of the calendar that is open (one at a time). */
type Dialog =
  | { kind: 'share'; id: string }
  | { kind: 'directory' }
  | { kind: 'create' }
  | { kind: 'rename'; id: string }
  | { kind: 'filter' }
  | { kind: 'message'; shown: ShownEvent; action: ResponseAction | 'cancel' }
  | null;

export function CalendarView({ user }: { user: User }) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new CalendarApi(client), [client]);
  const narrow = useNarrow();
  const [navOpen, setNavOpen] = useState(!narrow);
  const [kind, setKindState] = useState<CalendarViewKind>(() => (narrow ? 'day' : loadView()));
  const [anchor, setAnchor] = useState(() => startOfDay(new Date()));
  const [now, setNow] = useState(() => new Date());
  const [calendars, setCalendars] = useState<Calendar[]>([]);
  const [hidden, setHidden] = useState<Set<string>>(loadHidden);
  const [events, setEvents] = useState<ViewEvent[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [peek, setPeek] = useState<{ shown: ShownEvent; el: HTMLElement } | null>(null);
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<Pending>(null);
  const [draft, setDraft] = useState<EventDraft | null>(null);
  const [propose, setPropose] = useState<{ shown: ShownEvent; action: Exclude<ResponseAction, 'accept'> } | null>(null);
  const [reload, setReload] = useState(0);
  const [shared, setShared] = useState<SharedCalendar[]>([]);
  const [filter, setFilterState] = useState<CalendarFilter>(loadFilter);
  const [split, setSplitState] = useState(() => globalThis.localStorage?.getItem(SPLIT_KEY) === '1');
  const [dialog, setDialog] = useState<Dialog>(null);
  const master = useMasterCategories();
  const seq = useRef(0);
  const setFilter = (f: CalendarFilter) => {
    setFilterState(f);
    saveFilter(f);
  };
  const setSplit = (on: boolean) => {
    setSplitState(on);
    globalThis.localStorage?.setItem(SPLIT_KEY, on ? '1' : '0');
  };

  const setKind = (k: CalendarViewKind) => {
    setKindState(k);
    globalThis.localStorage?.setItem(VIEW_KEY, k);
  };

  useEffect(() => {
    const t = setInterval(() => setNow(new Date()), 60_000);
    return () => clearInterval(t);
  }, []);

  // The calendars (default first).
  const loadCalendars = useCallback(() => {
    api.calendars().then(
      (cals) => setCalendars([...cals].sort((a, b) => Number(b.isDefaultCalendar) - Number(a.isDefaultCalendar))),
      (e: Error) => setError(e.message),
    );
  }, [api]);
  useEffect(loadCalendars, [loadCalendars]);
  const loadShared = useCallback(() => {
    api.sharedCalendars().then(setShared, () => setShared([]));
  }, [api]);
  useEffect(loadShared, [loadShared]);

  const colors = useMemo(
    () => new Map<string, string>([...calendars.map((c, i): [string, string] => [c.id, c.hexColor || calendarColor(i)]), ...shared.map((c, i): [string, string] => [`shared:${c.id}`, calendarColor(calendars.length + i)])]),
    [calendars, shared],
  );
  const shownShared = useMemo(() => shared.filter((c) => !hidden.has(`shared:${c.id}`)), [shared, hidden]);
  const shownCalendars = useMemo(() => calendars.filter((c) => !hidden.has(c.id)), [calendars, hidden]);
  // Settings > Calendar > View (first day of the week, work days, time scale): re-read when they change.
  const prefsVersion = useCalendarPrefsVersion();
  const days = useMemo(() => viewDays(kind, anchor), [kind, anchor, prefsVersion]);
  const range = useMemo(() => viewRange(kind, anchor), [kind, anchor, prefsVersion]);

  // The events of the shown calendars over the days on screen.
  useEffect(() => {
    if (!calendars.length) return;
    const n = ++seq.current;
    setLoading(true);
    // A shared calendar whose owner gave Reviewer rights or more is read as events; the others as free/busy (getSchedule).
    const full = shownShared.filter((c) => c.detail === 'events');
    const busyOnly = shownShared.filter((c) => c.detail !== 'events');
    const others = busyOnly.length ? api.schedule(busyOnly.map((c) => c.id), range.start, range.end, 30).catch(() => []) : Promise.resolve([]);
    const whole = Promise.all(full.map((c) => api.sharedView(c.id, c.name, c.canEdit, range.start, range.end).catch(() => [] as ViewEvent[])));
    Promise.all([Promise.all(shownCalendars.map((c) => api.view(c.id, range.start, range.end))), others, whole]).then(
      ([lists, infos, wholes]) => {
        if (n !== seq.current) return;
        const theirs = busyOnly.flatMap((c) => sharedEvents(c.id, c.name, infos.find((i) => i.scheduleId.toLowerCase() === c.id.toLowerCase())));
        setEvents([...lists.flat(), ...wholes.flat(), ...theirs]);
        setError(null);
        setLoading(false);
      },
      (e: Error) => {
        if (n !== seq.current) return;
        setError(e.message);
        setLoading(false);
      },
    );
  }, [api, calendars, shownCalendars, shownShared, range.start.getTime(), range.end.getTime(), reload]); // eslint-disable-line react-hooks/exhaustive-deps

  const calendarIds = useMemo(() => new Set(calendars.map((c) => c.id)), [calendars]);
  useDebouncedLiveEvents((folders) => {
    if (folders === 'all') {
      loadCalendars();
      setReload((r) => r + 1);
    } else if ([...folders].some((f) => calendarIds.has(f))) setReload((r) => r + 1);
  });

  const shown: ShownEvent[] = useMemo(
    () =>
      events.filter((ev) => eventMatches(filter, ev)).flatMap((ev) => {
        const start = parseLocal(ev.start.dateTime);
        const end = parseLocal(ev.end.dateTime);
        if (!start || !end) return [];
        return [{ ev, start, end, color: eventColor(ev.categories ?? [], colors.get(ev.calendarId) ?? calendarColor(0)) }];
      }),
    [events, colors, filter],
  );

  const splitColumns = [...shownCalendars.map((c) => ({ id: c.id, name: c.name })), ...shownShared.map((c) => ({ id: `shared:${c.id}`, name: c.name }))];
  // Shared calendars the viewer may add events to (Editor rights): offered in the form's calendar list.
  const editableShared = useMemo(() => new Set(shared.filter((c) => c.canEdit && c.detail === 'events').map((c) => `shared:${c.id}`)), [shared]);
  const formCalendars = useMemo(
    () => [...calendars, ...shared.filter((c) => editableShared.has(`shared:${c.id}`)).map((c) => ({ ...(calendars[0] as Calendar), id: `shared:${c.id}`, name: c.name, isDefaultCalendar: false }))],
    [calendars, shared, editableShared],
  );
  const defaultCalendarId = calendars.find((c) => c.isDefaultCalendar)?.id ?? calendars[0]?.id ?? '';

  const newDraft = (start: Date, end: Date, allDay: boolean): EventDraft => {
    const { choice, custom } = choiceOf(null, start);
    return {
      id: null,
      calendarId: defaultCalendarId,
      subject: '',
      start,
      // The form shows an all-day event's last day.
      end: allDay ? addDays(end, -1) : end,
      allDay,
      location: '',
      attendees: [],
      original: [],
      body: '',
      showAs: allDay ? 'free' : 'busy',
      reminder: allDay ? 1080 : DEFAULT_REMINDER_MINUTES,
      categories: [],
      sensitivity: 'normal',
      responseRequested: true,
      allowNewTimeProposals: true,
      repeat: choice,
      custom,
      canRepeat: true,
    };
  };

  const newEvent = (allDay = false) => {
    const day = kind === 'month' || !days.some((d) => d.getTime() === startOfDay(now).getTime()) ? days[0] : startOfDay(now);
    const pick = kind === 'month' ? (anchor.getMonth() === now.getMonth() && anchor.getFullYear() === now.getFullYear() ? startOfDay(now) : anchor) : day;
    const t = allDay ? { start: startOfDay(pick), end: addDays(startOfDay(pick), 1) } : defaultNewEventTimes(pick, now);
    setDraft(newDraft(t.start, t.end, allDay));
  };

  // "Reply with meeting" of the mail ribbon (mail/meetingPrefill.ts): the new event opens with the subject and the
  // people of the message once the calendars are known.
  useEffect(() => {
    if (!defaultCalendarId) return;
    const p = takeMeetingPrefill();
    if (!p) return;
    const t = defaultNewEventTimes(startOfDay(now), now);
    setDraft({ ...newDraft(t.start, t.end, false), subject: p.subject, attendees: p.attendees });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [defaultCalendarId]);

  const editDraft = (e: CalendarEvent, calendarId: string, canRepeat: boolean): EventDraft => {
    const start = parseLocal(e.start.dateTime) ?? new Date();
    const end = parseLocal(e.end.dateTime) ?? start;
    const { choice, custom } = choiceOf(e.recurrence, start);
    return {
      id: e.id,
      calendarId,
      subject: e.subject,
      start,
      end: e.isAllDay ? addDays(end, -1) : end,
      allDay: e.isAllDay,
      location: e.location?.displayName ?? '',
      attendees: e.attendees.filter((a) => a.type !== 'resource').map((a) => a.emailAddress),
      optional: e.attendees.filter((a) => a.type === 'optional').map((a) => a.emailAddress.address.toLowerCase()),
      original: e.attendees.map((a) => ({ type: a.type, emailAddress: a.emailAddress })),
      body: bodyText(e.body),
      bodyHtml: e.body?.contentType === 'html' ? cleanHtml(e.body.content) : textToHtml(bodyText(e.body)),
      categories: e.categories ?? [],
      sensitivity: e.sensitivity === 'private' ? 'private' : 'normal',
      responseRequested: e.responseRequested !== false,
      allowNewTimeProposals: e.allowNewTimeProposals !== false,
      showAs: e.showAs,
      reminder: e.isReminderOn ? e.reminderMinutesBeforeStart : null,
      repeat: choice,
      custom,
      canRepeat,
    };
  };

  const fail = (e: unknown) => setError(e instanceof Error ? e.message : 'The calendar could not be changed.');

  const run = async (scope: SeriesScope, p: NonNullable<Pending>) => {
    const ev = p.shown.ev;
    const id = targetId(ev, scope);
    setBusy(true);
    try {
      if (p.kind === 'edit') {
        const full = ev.sharedOwner ? await api.sharedEvent(ev.sharedOwner, id) : await api.event(id);
        setDraft(editDraft(full, ev.calendarId, scope === 'series' || !needsSeriesPrompt(ev)));
      } else if (p.kind === 'delete') {
        if (ev.sharedOwner) await api.removeSharedEvent(ev.sharedOwner, id);
        else if (ev.isOrganizer && ev.attendees.length > 0 && !ev.isCancelled) await api.cancel(id, p.comment);
        else await api.remove(id);
        setReload((r) => r + 1);
      } else if (p.kind === 'respond' && p.action) {
        await api.respond(id, p.action, p.send ?? true, p.proposed, p.comment);
        setReload((r) => r + 1);
      }
      setPeek(null);
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
    }
  };

  const act = (p: NonNullable<Pending>) => {
    // A series asks first; a plain delete asks to confirm.
    if (needsSeriesPrompt(p.shown.ev) || p.kind === 'delete') setPending(p);
    else void run('occurrence', p);
  };

  const save = async (input: EventInput, calendarId: string) => {
    if (!draft) return;
    const owner = calendarId.startsWith('shared:') ? calendarId.slice('shared:'.length) : null;
    if (draft.id) await (owner ? api.updateShared(owner, draft.id, input) : api.update(draft.id, input));
    else await (owner ? api.createShared(owner, input) : api.create(calendarId || null, input));
    setDraft(null);
    setReload((r) => r + 1);
  };

  const move = async (s: ShownEvent, start: Date, end: Date) => {
    const ev = s.ev;
    // Attendees cannot move the organizer's meeting.
    if (ev.readOnly || (ev.attendees.length > 0 && !ev.isOrganizer)) return;
    const zone = browserTimeZone();
    const text = (d: Date) => ({ dateTime: toLocalText(d), timeZone: zone });
    // Show the new place at once; the reload brings the server's answer.
    setEvents((list) => list.map((x) => (x === ev ? { ...x, start: text(start), end: text(end) } : x)));
    try {
      await (ev.sharedOwner ? api.updateShared(ev.sharedOwner, ev.id, { start: text(start), end: text(end) }) : api.update(ev.id, { start: text(start), end: text(end) }));
    } catch (e) {
      fail(e);
    }
    setReload((r) => r + 1);
  };

  // The ribbon's commands as 365 has them (captures calendar-ribbon-home / -view): Day is split (its menu), the other views are
  // toggles, Filter shows "Filter applied" while a filter is on.
  const filtered = isFiltered(filter);
  const settings = useSettings();
  const viewItems = (): CItem[] =>
    VIEW_KINDS.map((k): CItem => {
      const item: CItem = { id: `view-${k}`, name: VIEW_LABEL[k], icon: VIEW_ICON32[k], iconSm: VIEW_ICON[k], size: 'large', pressed: kind === k, onClick: () => setKind(k) };
      return k === 'day' ? { ...item, split: { name: 'Expand to see more Day options', menu: [{ id: 'day-1', label: '1 day', checked: kind === 'day', onClick: () => setKind('day') }] } } : item;
    });
  // 365's View > Time scale: a menu of the slot lengths, checked for the one in use.
  const timeScaleItem: CItem = {
    id: 'timescale',
    name: 'Time scale',
    icon: <Clock32Regular />,
    iconSm: <Clock20Regular />,
    size: 'large',
    menu: TIME_SCALES.map((n) => ({ id: `scale-${n}`, label: timeScaleLabel(n), checked: TIME_SCALE === n, onClick: () => void settings?.setTimeScale(n) })),
  };
  const splitItem: CItem = { id: 'split', name: 'Split view', icon: <SplitHorizontal32Regular />, iconSm: <SplitHorizontal20Regular />, size: 'large', pressed: split, disabled: shownCalendars.length + shownShared.length < 2, onClick: () => setSplit(!split) };
  const filterItem: CItem = {
    id: 'filter',
    name: filtered ? 'Filter applied' : 'Filter',
    icon: <Filter32Regular />,
    iconSm: <Filter20Regular />,
    size: 'large',
    menu: [
      { id: 'filter-options', label: 'Filter options', onClick: () => setDialog({ kind: 'filter' }) },
      { id: 'filter-clear', label: 'Clear filter', disabled: !filtered, onClick: () => setFilter(NO_FILTER) },
    ],
  };
  const home: CGroup[] = [
    {
      id: 'new',
      label: 'New',
      cols: [
        {
          id: 'new-event',
          name: 'New event',
          icon: <CalendarEdit32Regular />,
          iconSm: <CalendarAdd20Regular />,
          size: 'large',
          lead: true,
          width: 45,
          blue: true,
          onClick: () => newEvent(false),
          split: {
            name: 'Expand to see more New options',
            menu: [
              { id: 'event', label: 'Event', onClick: () => newEvent(false) },
              { id: 'allday', label: 'All-day event', onClick: () => newEvent(true) },
            ],
          },
        },
      ],
    },
    { id: 'views', label: 'Arrange', cols: [...viewItems(), splitItem] },
    { id: 'filter', label: 'Filter', cols: [filterItem] },
    {
      id: 'share',
      label: 'Share',
      cols: [
        { id: 'share', name: 'Share calendar', icon: <Share32Regular />, iconSm: <Share20Regular />, size: 'large', onClick: () => setDialog({ kind: 'share', id: defaultCalendarId }) },
        { id: 'print', name: 'Print', icon: <Print32Regular />, iconSm: <Print20Regular />, size: 'large', onClick: () => window.print() },
      ],
    },
  ];
  const view: CGroup[] = [
    { id: 'views', label: 'Arrange', cols: [...viewItems(), splitItem] },
    { id: 'scale', label: 'Time scale', cols: [timeScaleItem] },
    { id: 'filter', label: 'Filter', cols: [filterItem] },
    {
      id: 'settings',
      label: 'Settings',
      cols: [{ id: 'calendar-settings', name: 'Calendar settings', icon: <CalendarSettings32Regular />, iconSm: <CalendarSettings20Regular />, size: 'large', disabled: !settings, onClick: () => settings?.open('calendar/view') }],
    },
  ];

  const step = (dir: 1 | -1) => setAnchor((a) => stepAnchor(kind, a, dir));
  const unit = kind === 'day' ? 'day' : kind === 'month' ? 'month' : 'week';

  // The title-bar search: events of every calendar in the next (or past) 12 months.
  const { query, setQuery } = useShellSearch();
  const [period, setPeriod] = useState<SearchPeriod>('upcoming');
  const [found, setFound] = useState<ShownEvent[] | null>(null);
  useEffect(() => {
    if (!query) return;
    let live = true;
    setFound(null);
    const today = startOfDay(new Date());
    const [from, to] = period === 'upcoming' ? [today, addDays(today, 365)] : [addDays(today, -365), addDays(today, 1)];
    api.search(query, from, to).then(
      (list) => {
        if (!live) return;
        const color = colors.get(defaultCalendarId) ?? calendarColor(0);
        const rows = list.flatMap((ev) => {
          const start = parseLocal(ev.start.dateTime);
          const end = parseLocal(ev.end.dateTime);
          return start && end ? [{ ev: { ...ev, calendarId: defaultCalendarId }, start, end, color: eventColor(ev.categories ?? [], color) }] : [];
        });
        // The past: the latest first.
        setFound(period === 'past' ? rows.reverse() : rows);
      },
      (e: Error) => {
        if (!live) return;
        setError(e.message);
        setFound([]);
      },
    );
    return () => {
      live = false;
    };
  }, [api, query, period, reload, colors, defaultCalendarId]);

  // Keyboard shortcuts (Outlook scheme), while no form or question is open and the focus is not in a text field.
  const selectedEvent = (): ShownEvent | null => {
    if (peek) return peek.shown;
    const el = (document.activeElement as HTMLElement | null)?.closest?.('[data-event-key]');
    const key = el?.getAttribute('data-event-key');
    return (key && shown.find((e) => `${e.ev.id}|${e.ev.calendarId}` === key)) || null;
  };
  const onKey = useRef<(e: KeyboardEvent) => void>(() => undefined);
  onKey.current = (e: KeyboardEvent) => {
    if (e.defaultPrevented || draft || pending || propose || isTyping(e.target)) return;
    const a = calendarShortcut(e);
    if (!a) return;
    if (a.type === 'delete') {
      const sel = selectedEvent();
      if (!sel) return;
      e.preventDefault();
      act({ kind: 'delete', shown: sel });
      return;
    }
    e.preventDefault();
    if (a.type === 'new') newEvent(false);
    else if (a.type === 'today') setAnchor(startOfDay(new Date()));
    else if (a.type === 'view') setKind(a.kind);
    else if (a.unit === 'period') step(a.dir);
    else if (a.unit === 'day') setAnchor((x) => addDays(x, a.dir));
    else if (a.unit === 'week') setAnchor((x) => addDays(x, 7 * a.dir));
    else setAnchor((x) => addMonths(x, a.dir));
  };
  useEffect(() => {
    const h = (e: KeyboardEvent) => onKey.current(e);
    window.addEventListener('keydown', h);
    return () => window.removeEventListener('keydown', h);
  }, []);

  return (
    <div className={styles.root}>
      <AppRibbon navOpen={navOpen} onToggleNav={() => setNavOpen(!navOpen)} home={home} view={view} />
      <div className={styles.panes}>
        {navOpen && (
          <CalendarNav
            kind={kind}
            anchor={anchor}
            today={now}
            onPick={(d) => setAnchor(startOfDay(d))}
            calendars={calendars}
            colors={colors}
            hidden={hidden}
            onToggleCalendar={(id, on) => {
              const next = new Set(hidden);
              if (on) next.delete(id);
              else next.add(id);
              setHidden(next);
              globalThis.localStorage?.setItem(HIDDEN_KEY, JSON.stringify([...next]));
            }}
            shared={shared}
            onAddFromDirectory={() => setDialog({ kind: 'directory' })}
            onCreateCalendar={() => setDialog({ kind: 'create' })}
            onShowAll={() => {
              setHidden(new Set());
              globalThis.localStorage?.setItem(HIDDEN_KEY, '[]');
            }}
            onShare={(id) => setDialog({ kind: 'share', id })}
            onRename={(id) => setDialog({ kind: 'rename', id })}
            onDelete={(id) => {
              if (window.confirm(`Delete the calendar "${calendars.find((c) => c.id === id)?.name ?? ''}" and its events?`)) api.deleteCalendar(id).then(loadCalendars, fail);
            }}
            onRemoveShared={(address) => api.removeSharedCalendar(address).then(loadShared, fail)}
          />
        )}
        <main className={styles.main} aria-label={`calendar view, current time: ${now.toLocaleString()}`}>
          <div className={styles.toolbar} role="toolbar" aria-label="Date navigation">
            <Button appearance="subtle" icon={<CalendarToday20Regular />} onClick={() => setAnchor(startOfDay(new Date()))}>
              Today
            </Button>
            <Tooltip content={`Go to previous ${unit}`} relationship="label">
              <Button appearance="subtle" icon={<ArrowLeft20Regular />} onClick={() => step(-1)} />
            </Tooltip>
            <Tooltip content={`Go to next ${unit}`} relationship="label">
              <Button appearance="subtle" icon={<ArrowRight20Regular />} onClick={() => step(1)} />
            </Tooltip>
            <Text as="h2" className={styles.range} aria-live="polite">
              {rangeLabel(kind, anchor)}
            </Text>
            {loading && <Spinner size="tiny" aria-label="Loading events" />}
            <span className={styles.spacer} />
          </div>
          {error && (
            <MessageBar intent="error">
              <MessageBarBody>{error}</MessageBarBody>
            </MessageBar>
          )}
          {query ? (
            <SearchResults
              query={query}
              period={period}
              onPeriod={setPeriod}
              results={found}
              onOpen={(sh, el) => setPeek({ shown: sh, el })}
              onShow={(d) => {
                setAnchor(startOfDay(d));
                setQuery('');
              }}
              onClose={() => setQuery('')}
            />
          ) : kind === 'month' && !(split && splitColumns.length > 1) ? (
            <MonthGrid
              days={days}
              month={anchor.getMonth()}
              events={shown}
              now={now}
              onOpen={(s, el) => setPeek({ shown: s, el })}
              onCreate={(d) => {
                const t = defaultNewEventTimes(d, now);
                setDraft(newDraft(t.start, t.end, false));
              }}
              onOpenDay={(d) => {
                setAnchor(startOfDay(d));
                setKind('day');
              }}
            />
          ) : split && splitColumns.length > 1 ? (
            <div className={styles.split} aria-label="Split view">
              {splitColumns.map((col) => (
                <section key={col.id} className={styles.splitCol} aria-label={col.name}>
                  <div className={styles.splitHead}>
                    <span className={styles.swatch} style={{ backgroundColor: colors.get(col.id) }} />
                    {col.name}
                  </div>
                  {/* 365's month layout also takes the split mode (owa.2421 `isInSplitView` in the month rows): one month per calendar. */}
                  {kind === 'month' ? (
                    <MonthGrid
                      compact
                      days={days}
                      month={anchor.getMonth()}
                      events={shown.filter((e) => e.ev.calendarId === col.id)}
                      now={now}
                      onOpen={(s, el) => setPeek({ shown: s, el })}
                      onCreate={(d) => {
                        const t = defaultNewEventTimes(d, now);
                        setDraft({ ...newDraft(t.start, t.end, false), calendarId: col.id.startsWith('shared:') && !editableShared.has(col.id) ? defaultCalendarId : col.id });
                      }}
                      onOpenDay={(d) => {
                        setAnchor(startOfDay(d));
                        setKind('day');
                      }}
                    />
                  ) : (
                    <TimeGrid
                      days={days}
                      events={shown.filter((e) => e.ev.calendarId === col.id)}
                      now={now}
                      onOpen={(s, el) => setPeek({ shown: s, el })}
                      onCreate={(start, end, allDay) => setDraft({ ...newDraft(start, end, allDay), calendarId: col.id.startsWith('shared:') && !editableShared.has(col.id) ? defaultCalendarId : col.id })}
                      onMove={(s, start, end) => void move(s, start, end)}
                    />
                  )}
                </section>
              ))}
            </div>
          ) : (
            <TimeGrid
              days={days}
              events={shown}
              now={now}
              onOpen={(s, el) => setPeek({ shown: s, el })}
              onCreate={(start, end, allDay) => setDraft(newDraft(start, end, allDay))}
              onMove={(s, start, end) => void move(s, start, end)}
            />
          )}
        </main>
      </div>
      {peek && (
        <EventPeek
          shown={peek.shown}
          target={peek.el}
          busy={busy}
          onClose={() => setPeek(null)}
          onEdit={() => act({ kind: 'edit', shown: peek.shown })}
          onDelete={() => act({ kind: 'delete', shown: peek.shown })}
          onRespond={(action, send) => act({ kind: 'respond', shown: peek.shown, action, send })}
          onPropose={(action) => setPropose({ shown: peek.shown, action })}
          onRespondWithMessage={(action) => setDialog({ kind: 'message', shown: peek.shown, action })}
          onCancelWithMessage={() => setDialog({ kind: 'message', shown: peek.shown, action: 'cancel' })}
        />
      )}
      {dialog?.kind === 'share' && <ShareDialog api={api} calendars={calendars} initialId={dialog.id} onClose={() => setDialog(null)} />}
      {dialog?.kind === 'directory' && <AddFromDirectoryDialog api={api} onAdded={loadShared} onClose={() => setDialog(null)} />}
      {dialog?.kind === 'create' && <CalendarNameDialog title="Create blank calendar" initial="" confirm="Create" onConfirm={async (name) => void (await api.createCalendar(name), loadCalendars())} onClose={() => setDialog(null)} />}
      {dialog?.kind === 'rename' && (
        <CalendarNameDialog title="Rename calendar" initial={calendars.find((c) => c.id === dialog.id)?.name ?? ''} confirm="Save" onConfirm={async (name) => void (await api.renameCalendar(dialog.id, name), loadCalendars())} onClose={() => setDialog(null)} />
      )}
      {dialog?.kind === 'filter' && (
        <FilterDialog
          value={filter}
          categories={master.list.map((c) => c.displayName)}
          onApply={(f) => {
            setFilter(f);
            setDialog(null);
          }}
          onClose={() => setDialog(null)}
        />
      )}
      {dialog?.kind === 'message' && (
        <MessageDialog
          title={dialog.action === 'cancel' ? 'Cancel with a message' : dialog.action === 'accept' ? 'Accept with a message' : dialog.action === 'decline' ? 'Decline with a message' : 'Tentative with a message'}
          confirm={dialog.action === 'cancel' ? 'Send cancellation' : 'Send'}
          onClose={() => setDialog(null)}
          onSend={(comment) => {
            const d = dialog;
            setDialog(null);
            void run('occurrence', d.action === 'cancel' ? { kind: 'delete', shown: d.shown, comment } : { kind: 'respond', shown: d.shown, action: d.action, send: true, comment });
          }}
        />
      )}
      {pending && (
        <ChoiceDialog<SeriesScope>
          title={pending.kind === 'edit' ? 'Edit' : pending.kind === 'delete' ? (pending.shown.ev.isOrganizer && pending.shown.ev.attendees.length > 0 ? 'Cancel meeting' : 'Delete event') : 'Respond'}
          text={needsSeriesPrompt(pending.shown.ev) ? undefined : `${pending.shown.ev.subject || '(No title)'} will be ${pending.shown.ev.isOrganizer && pending.shown.ev.attendees.length > 0 ? 'cancelled, and the attendees told' : 'deleted'}.`}
          choices={
            needsSeriesPrompt(pending.shown.ev)
              ? [
                  { value: 'occurrence', label: 'This event' },
                  { value: 'series', label: 'All events in the series' },
                ]
              : undefined
          }
          confirm={pending.kind === 'delete' ? (pending.shown.ev.isOrganizer && pending.shown.ev.attendees.length > 0 ? 'Send cancellation' : 'Delete') : 'OK'}
          onConfirm={(scope) => {
            const p = pending;
            setPending(null);
            void run(scope ?? 'occurrence', p);
          }}
          onCancel={() => setPending(null)}
        />
      )}
      {propose && (
        <ProposeTimeDialog
          action={propose.action}
          start={propose.shown.start}
          end={propose.shown.end}
          onCancel={() => setPropose(null)}
          onSend={(start, end) => {
            const p = propose;
            setPropose(null);
            act({ kind: 'respond', shown: p.shown, action: p.action, send: true, proposed: { start, end } });
          }}
        />
      )}
      {draft && (
        <EventForm
          draft={draft}
          calendars={formCalendars}
          self={{ name: user.displayName, address: user.mail || user.userPrincipalName }}
          onSave={save}
          onClose={() => setDraft(null)}
        />
      )}
    </div>
  );
}
