// The new / edit event form (analysis/95-webmail.md §2.11): a full-window dialog with a command bar (Save,
// Discard), the title, attendees (people search), start and end with an all-day switch, Repeat, location, the
// calendar, Show as, the reminder and the description; on the right the free/busy of the attendees for the day
// (POST /me/calendar/getSchedule). Escape or Discard closes it without saving.

import {
  Button,
  Dialog,
  DialogBody,
  DialogSurface,
  Field,
  Input,
  Menu,
  MenuItem,
  MenuItemCheckbox,
  MenuList,
  MenuPopover,
  MenuTrigger,
  MessageBar,
  MessageBarBody,
  Select,
  Switch,
  Text,
  ToggleButton,
  Tab,
  TabList,
  Toolbar,
  ToolbarDivider,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { CalendarClock20Regular, Dismiss20Regular, LockClosed20Regular, LockClosed20Filled, MailCheckmark20Regular, Save20Regular, Tag20Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import { useApi } from '../api/context';
import type { EmailAddress } from '../api/types';
import { PeoplePicker } from '../people/PeoplePicker';
import { TagIcon } from '../mail/categories/Categorize';
import { categoryColor } from '../mail/categories/colors';
import { useMasterCategories } from '../mail/categories/store';
import { DescriptionEditor, textToHtml } from './DescriptionEditor';
import { SchedulingAssistant } from './SchedulingAssistant';
import { suggestedTimes, type SuggestedTime } from './scheduling';
import { CalendarApi } from './api';
import {
  HALF_HOURS,
  WEEKDAYS,
  addDays,
  atMinutes,
  browserTimeZone,
  formatShortDate,
  formatTime,
  minutesOfDay,
  parseDateText,
  startOfDay,
  toDateText,
} from './dates';
import { DAY_NAMES, repeatLabel, type CustomRepeat, type CustomUnit, type RepeatChoice } from './recurrence';
import { eventInput, type EventDraft } from './eventInput';
import type { Calendar, EventInput, ScheduleInformation, ShowAs } from './types';

const useStyles = makeStyles({
  surface: { width: 'min(1090px, calc(100vw - 32px))', maxWidth: 'none', height: 'calc(100vh - 48px)', padding: 0, display: 'flex', flexDirection: 'column' },
  bar: { margin: '12px 16px 0', padding: '4px 8px', borderRadius: tokens.borderRadiusXLarge, boxShadow: tokens.shadow4, backgroundColor: tokens.colorNeutralBackground1, flexShrink: 0 },
  save: { fontWeight: tokens.fontWeightSemibold },
  tabs: { margin: '8px 16px 0', flexShrink: 0 },
  assistant: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalM, padding: '12px 24px 16px', overflow: 'auto' },
  content: { flex: 1, minHeight: 0, display: 'flex', gap: tokens.spacingHorizontalXXL, padding: '16px 24px', overflow: 'auto' },
  form: { flex: '1 1 600px', minWidth: 0, display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalM },
  title: { fontSize: tokens.fontSizeBase400, height: '40px' },
  row: { display: 'flex', alignItems: 'flex-end', gap: tokens.spacingHorizontalS, flexWrap: 'wrap' },
  date: { width: '150px' },
  time: { width: '120px' },
  days: { display: 'flex', gap: '4px' },
  side: { flex: '0 1 380px', minWidth: '260px', display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalS },
  sched: { display: 'grid', gridTemplateColumns: '110px 1fr', rowGap: '6px', alignItems: 'center' },
  name: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200 },
  strip: { position: 'relative', height: '18px', display: 'flex', backgroundColor: tokens.colorNeutralBackground3, borderRadius: '2px', overflow: 'hidden' },
  slot: { flex: 1 },
  proposed: { position: 'absolute', top: 0, bottom: 0, border: `2px solid ${tokens.colorBrandStroke1}`, boxSizing: 'border-box', pointerEvents: 'none' },
  legend: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  description: { minHeight: '220px', flex: 1, display: 'flex', flexDirection: 'column' },
  optionalLink: { alignSelf: 'flex-start' },
});

/** The free/busy colours (availabilityView digits: 0 free, 1 tentative, 2 busy, 3 away, 4 elsewhere). */
const FB_COLOR: Record<string, string> = {
  '0': 'transparent',
  '1': 'repeating-linear-gradient(45deg, #479EF5 0 3px, transparent 3px 6px)',
  '2': '#479EF5',
  '3': '#8764B8',
  '4': '#4DA64D',
};

export const REMINDERS: { label: string; minutes: number | null }[] = [
  { label: "Don't remind me", minutes: null },
  { label: 'At time of event', minutes: 0 },
  { label: '5 minutes before', minutes: 5 },
  { label: '15 minutes before', minutes: 15 },
  { label: '30 minutes before', minutes: 30 },
  { label: '1 hour before', minutes: 60 },
  { label: '2 hours before', minutes: 120 },
  { label: '1 day before', minutes: 1440 },
  { label: '1 week before', minutes: 10080 },
];

const SHOW_AS: { value: ShowAs; label: string }[] = [
  { value: 'free', label: 'Free' },
  { value: 'workingElsewhere', label: 'Working elsewhere' },
  { value: 'tentative', label: 'Tentative' },
  { value: 'busy', label: 'Busy' },
  { value: 'oof', label: 'Away' },
];

export interface EventFormProps {
  draft: EventDraft;
  calendars: Calendar[];
  /** The signed-in user (shown first in the free/busy). */
  self: EmailAddress;
  onSave: (input: EventInput, calendarId: string) => Promise<void>;
  onClose: () => void;
}

function timeOptions(current: number): number[] {
  return HALF_HOURS.includes(current) ? HALF_HOURS : [...HALF_HOURS, current].sort((a, b) => a - b);
}

export function EventForm({ draft, calendars, self, onSave, onClose }: EventFormProps) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new CalendarApi(client), [client]);
  const [d, setD] = useState<EventDraft>(draft);
  const [before] = useState<EventDraft>(draft);
  const [bodyDirty, setBodyDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [schedule, setSchedule] = useState<ScheduleInformation[] | null>(null);
  const [tab, setTab] = useState<'event' | 'scheduling'>('event');
  const [suggestions, setSuggestions] = useState<SuggestedTime[]>([]);

  const master = useMasterCategories();
  const [showOptional, setShowOptional] = useState(() => (draft.optional ?? []).length > 0);
  const set = (patch: Partial<EventDraft>) => setD((x) => ({ ...x, ...patch }));
  const optionalSet = useMemo(() => new Set(d.optional ?? []), [d.optional]);
  const requiredPeople = d.attendees.filter((a) => !optionalSet.has(a.address.toLowerCase()));
  const optionalPeople = d.attendees.filter((a) => optionalSet.has(a.address.toLowerCase()));
  // Both pickers edit the one attendee list; the optional ones are kept by address.
  const setPeople = (required: EmailAddress[], optional: EmailAddress[]) => {
    const seen = new Set<string>();
    const all = [...required, ...optional].filter((a) => (seen.has(a.address.toLowerCase()) ? false : (seen.add(a.address.toLowerCase()), true)));
    set({ attendees: all, optional: optional.filter((a) => seen.has(a.address.toLowerCase())).map((a) => a.address.toLowerCase()) });
  };
  const zone = browserTimeZone();

  // Keep the length when the start moves (Outlook).
  const setStart = (start: Date) => setD((x) => ({ ...x, start, end: new Date(start.getTime() + (x.end.getTime() - x.start.getTime())) }));

  const people = useMemo(() => [self, ...d.attendees.filter((a) => a.address.toLowerCase() !== self.address.toLowerCase())], [self, d.attendees]);
  const day = startOfDay(d.start);
  const peopleKey = people.map((p) => p.address).join(',');
  useEffect(() => {
    let live = true;
    const t = setTimeout(() => {
      api.schedule(people.map((p) => p.address), day, addDays(day, 1), 30).then(
        (s) => live && setSchedule(s),
        () => live && setSchedule(null),
      );
    }, 300);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, peopleKey, day.getTime()]);

  // The server's suggested times (MeetingSuggester) for the next week from the chosen day: everybody invited, working hours.
  const minutes = Math.max(30, Math.round((d.end.getTime() - d.start.getTime()) / 60_000));
  useEffect(() => {
    if (d.allDay) {
      setSuggestions([]);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      api.findMeetingTimes(d.attendees, day, 7, minutes).then(
        (r) => live && setSuggestions(suggestedTimes(r.meetingTimeSuggestions)),
        () => live && setSuggestions([]),
      );
    }, 400);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, peopleKey, day.getTime(), minutes, d.allDay]);

  const invalid = d.allDay ? startOfDay(d.end) < startOfDay(d.start) : d.end.getTime() < d.start.getTime();

  const save = async () => {
    if (invalid) {
      setError("The end time can't be before the start time.");
      return;
    }
    const input = eventInput(d, d.id ? before : null, zone, bodyDirty);
    // An edit that changed nothing has nothing to send.
    if (d.id && Object.keys(input).length === 0) {
      onClose();
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await onSave(input, d.calendarId);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The event could not be saved.');
      setSaving(false);
    }
  };

  const proposedLeft = (minutesOfDay(d.start) / (24 * 60)) * 100;
  const proposedWidth = d.allDay ? 100 : (Math.max(15, (d.end.getTime() - d.start.getTime()) / 60_000) / (24 * 60)) * 100;

  const dateInput = (label: string, value: Date, onPick: (x: Date) => void) => (
    <Field label={label} className={styles.date}>
      <Input
        type="date"
        value={toDateText(value)}
        onChange={(_, v) => {
          const p = parseDateText(v.value);
          if (p) onPick(atMinutes(p, minutesOfDay(value)));
        }}
      />
    </Field>
  );
  const timeSelect = (label: string, value: Date, onPick: (x: Date) => void) => (
    <Field label={label} className={styles.time}>
      <Select value={String(minutesOfDay(value))} onChange={(_, v) => onPick(atMinutes(value, Number(v.value)))}>
        {timeOptions(minutesOfDay(value)).map((m) => (
          <option key={m} value={m}>
            {formatTime(atMinutes(value, m))}
          </option>
        ))}
      </Select>
    </Field>
  );

  const c = d.custom;
  const setCustom = (patch: Partial<CustomRepeat>) => set({ custom: { ...c, ...patch } });

  return (
    <Dialog open modalType="modal" onOpenChange={(_, x) => !x.open && onClose()}>
      <DialogSurface className={styles.surface} aria-label={d.id ? 'Edit event' : 'New event'}>
        <DialogBody style={{ display: 'contents' }}>
          <Toolbar className={styles.bar} aria-label="Event commands">
            <Button appearance="primary" className={styles.save} icon={<Save20Regular />} onClick={save} disabled={saving}>
              Save
            </Button>
            <ToolbarDivider />
            <Button appearance="subtle" icon={<Dismiss20Regular />} onClick={onClose} disabled={saving}>
              Discard
            </Button>
            <ToolbarDivider />
            <Menu checkedValues={{ response: [...(d.responseRequested === false ? [] : ['request']), ...(d.allowNewTimeProposals === false ? [] : ['propose'])] }} onCheckedValueChange={(_, x) => set({ responseRequested: x.checkedItems.includes('request'), allowNewTimeProposals: x.checkedItems.includes('propose') })}>
              <MenuTrigger disableButtonEnhancement>
                <Button appearance="subtle" icon={<MailCheckmark20Regular />} disabled={d.attendees.length === 0 && !d.id}>
                  Response options
                </Button>
              </MenuTrigger>
              <MenuPopover>
                <MenuList>
                  <MenuItemCheckbox name="response" value="request">
                    Request responses
                  </MenuItemCheckbox>
                  <MenuItemCheckbox name="response" value="propose">
                    Allow new time proposals
                  </MenuItemCheckbox>
                </MenuList>
              </MenuPopover>
            </Menu>
            <Menu checkedValues={{ cat: d.categories ?? [] }} onCheckedValueChange={(_, x) => set({ categories: x.checkedItems })}>
              <MenuTrigger disableButtonEnhancement>
                <Button appearance="subtle" icon={<Tag20Regular />}>
                  Categorize
                </Button>
              </MenuTrigger>
              <MenuPopover>
                <MenuList>
                  {master.list.length === 0 && <MenuItem disabled>No categories</MenuItem>}
                  {master.list.map((c) => (
                    <MenuItemCheckbox key={c.id} name="cat" value={c.displayName} icon={<TagIcon color={categoryColor(c.color).bg} />}>
                      {c.displayName}
                    </MenuItemCheckbox>
                  ))}
                </MenuList>
              </MenuPopover>
            </Menu>
            <ToggleButton appearance="subtle" icon={d.sensitivity === 'private' ? <LockClosed20Filled /> : <LockClosed20Regular />} checked={d.sensitivity === 'private'} onClick={() => set({ sensitivity: d.sensitivity === 'private' ? 'normal' : 'private' })}>
              Private
            </ToggleButton>
          </Toolbar>
          {error && (
            <MessageBar intent="error" style={{ margin: '8px 24px 0' }}>
              <MessageBarBody>{error}</MessageBarBody>
            </MessageBar>
          )}
          <TabList className={styles.tabs} selectedValue={tab} onTabSelect={(_, t) => setTab(t.value as 'event' | 'scheduling')} aria-label="Event form views">
            <Tab value="event">Event</Tab>
            <Tab value="scheduling">Scheduling assistant</Tab>
          </TabList>
          {tab === 'scheduling' ? (
            <div className={styles.assistant}>
              <PeoplePicker label="Invite required attendees" placeholder="Invite required attendees" value={requiredPeople} onChange={(v) => setPeople(v, optionalPeople)} />
              <PeoplePicker label="Invite optional attendees" placeholder="Invite optional attendees" value={optionalPeople} onChange={(v) => setPeople(requiredPeople, v)} />
              <SchedulingAssistant
                people={people}
                selfAddress={self.address}
                schedule={schedule}
                interval={30}
                start={d.start}
                end={d.allDay ? addDays(startOfDay(d.end), 1) : d.end}
                allDay={d.allDay}
                suggestions={suggestions}
                original={before.id ? { start: before.start, end: before.end, allDay: before.allDay } : null}
                onChange={(start, end) => set(d.allDay ? { start, end: addDays(end, -1) } : { start, end })}
              />
            </div>
          ) : (
          <div className={styles.content}>
            <div className={styles.form}>
              <Input
                className={styles.title}
                appearance="underline"
                placeholder="Add a title"
                aria-label="Title"
                value={d.subject}
                maxLength={255}
                onChange={(_, v) => set({ subject: v.value })}
                autoFocus
              />
              <PeoplePicker label="Invite required attendees" placeholder="Invite required attendees" value={requiredPeople} onChange={(v) => setPeople(v, optionalPeople)} />
              {showOptional ? (
                <PeoplePicker label="Invite optional attendees" placeholder="Invite optional attendees" value={optionalPeople} onChange={(v) => setPeople(requiredPeople, v)} />
              ) : (
                <Button className={styles.optionalLink} appearance="transparent" size="small" onClick={() => setShowOptional(true)}>
                  Optional
                </Button>
              )}
              <div className={styles.row}>
                {dateInput('Start date', d.start, setStart)}
                {!d.allDay && timeSelect('Start time', d.start, setStart)}
                {dateInput('End date', d.end, (end) => set({ end }))}
                {!d.allDay && timeSelect('End time', d.end, (end) => set({ end }))}
                <Switch label="All day" checked={d.allDay} onChange={(_, v) => set({ allDay: v.checked })} />
                {!d.allDay && (
                  <Menu>
                    <MenuTrigger disableButtonEnhancement>
                      <Button appearance="subtle" icon={<CalendarClock20Regular />} disabled={suggestions.length === 0} aria-label="Suggested times">
                        Suggested times
                      </Button>
                    </MenuTrigger>
                    <MenuPopover>
                      <MenuList>
                        {suggestions.map((m) => (
                          <MenuItem key={m.start.getTime()} onClick={() => set({ start: m.start, end: m.end })} secondaryContent={m.everyoneFree ? 'Everyone is free' : `${m.confidence}% free`}>
                            {`${formatShortDate(m.start)}, ${formatTime(m.start)} - ${formatTime(m.end)}`}
                          </MenuItem>
                        ))}
                      </MenuList>
                    </MenuPopover>
                  </Menu>
                )}
              </div>
              {d.canRepeat && (
                <div className={styles.row}>
                  <Field label="Repeat">
                    <Select value={d.repeat} onChange={(_, v) => set({ repeat: v.value as RepeatChoice })}>
                      {(['none', 'daily', 'weekdays', 'weekly', 'monthly', 'yearly', 'custom'] as RepeatChoice[]).map((r) => (
                        <option key={r} value={r}>
                          {repeatLabel(r, d.start)}
                        </option>
                      ))}
                    </Select>
                  </Field>
                  {d.repeat === 'custom' && (
                    <>
                      <Field label="Every" style={{ width: '80px' }}>
                        <Input type="number" min={1} max={999} value={String(c.interval)} onChange={(_, v) => setCustom({ interval: Number(v.value) || 1 })} />
                      </Field>
                      <Field label="Unit">
                        <Select value={c.unit} onChange={(_, v) => setCustom({ unit: v.value as CustomUnit })}>
                          <option value="day">day</option>
                          <option value="week">week</option>
                          <option value="month">month</option>
                          <option value="year">year</option>
                        </Select>
                      </Field>
                      {c.unit === 'week' && (
                        <div className={styles.days} role="group" aria-label="Days of the week">
                          {WEEKDAYS.map((w, i) => (
                            <ToggleButton
                              key={w}
                              size="small"
                              shape="circular"
                              aria-label={w}
                              title={DAY_NAMES[i]}
                              checked={c.days.includes(i)}
                              onClick={() => setCustom({ days: c.days.includes(i) ? c.days.filter((x) => x !== i) : [...c.days, i] })}
                            >
                              {w[0]}
                            </ToggleButton>
                          ))}
                        </div>
                      )}
                      <Field label="Ends">
                        <Select
                          value={c.end.type}
                          onChange={(_, v) =>
                            setCustom({
                              end:
                                v.value === 'endDate'
                                  ? { type: 'endDate', date: toDateText(addDays(d.start, 30)) }
                                  : v.value === 'numbered'
                                    ? { type: 'numbered', count: 10 }
                                    : { type: 'noEnd' },
                            })
                          }
                        >
                          <option value="noEnd">Never</option>
                          <option value="endDate">On date</option>
                          <option value="numbered">After occurrences</option>
                        </Select>
                      </Field>
                      {c.end.type === 'endDate' && (
                        <Field label="End by">
                          <Input type="date" value={c.end.date} onChange={(_, v) => setCustom({ end: { type: 'endDate', date: v.value } })} />
                        </Field>
                      )}
                      {c.end.type === 'numbered' && (
                        <Field label="Occurrences" style={{ width: '110px' }}>
                          <Input type="number" min={1} max={999} value={String(c.end.count)} onChange={(_, v) => setCustom({ end: { type: 'numbered', count: Number(v.value) || 1 } })} />
                        </Field>
                      )}
                    </>
                  )}
                </div>
              )}
              <Field label="Location">
                <Input value={d.location} maxLength={255} onChange={(_, v) => set({ location: v.value })} placeholder="Add a location" />
              </Field>
              <div className={styles.row}>
                {!d.id && calendars.length > 1 && (
                  <Field label="Calendar">
                    <Select value={d.calendarId} onChange={(_, v) => set({ calendarId: v.value })}>
                      {calendars.map((cal) => (
                        <option key={cal.id} value={cal.id}>
                          {cal.name}
                        </option>
                      ))}
                    </Select>
                  </Field>
                )}
                <Field label="Show as">
                  <Select value={d.showAs} onChange={(_, v) => set({ showAs: v.value as ShowAs })}>
                    {SHOW_AS.map((s) => (
                      <option key={s.value} value={s.value}>
                        {s.label}
                      </option>
                    ))}
                  </Select>
                </Field>
                <Field label="Reminder">
                  <Select value={d.reminder === null ? 'none' : String(d.reminder)} onChange={(_, v) => set({ reminder: v.value === 'none' ? null : Number(v.value) })}>
                    {(REMINDERS.some((r) => r.minutes === d.reminder) ? REMINDERS : [...REMINDERS, { label: `${d.reminder} minutes before`, minutes: d.reminder }]).map((r) => (
                      <option key={r.label} value={r.minutes === null ? 'none' : String(r.minutes)}>
                        {r.label}
                      </option>
                    ))}
                  </Select>
                </Field>
              </div>
              <div className={styles.description}>
                <DescriptionEditor
                  initialHtml={d.bodyHtml ?? textToHtml(d.body)}
                  onChange={(html, text) => {
                    setBodyDirty(true);
                    set({ bodyHtml: html, body: text });
                  }}
                />
              </div>
            </div>
            <aside className={styles.side} aria-label="Scheduling">
              <Text weight="semibold">{day.toDateString()}</Text>
              <Text className={styles.legend}>Free/busy of the attendees (12 AM to 12 AM); the outline is this event.</Text>
              <div className={styles.sched}>
                {people.map((p) => {
                  const info = schedule?.find((s) => s.scheduleId.toLowerCase() === p.address.toLowerCase());
                  const view = info?.availabilityView ?? '';
                  return [
                    <Text key={`n:${p.address}`} className={styles.name} title={p.address}>
                      {p.address === self.address ? 'You' : p.name || p.address}
                    </Text>,
                    <div key={`s:${p.address}`} className={styles.strip} title={info?.error ? info.error.message : undefined}>
                      {Array.from({ length: 48 }, (_, i) => (
                        <span key={i} className={styles.slot} style={{ background: FB_COLOR[view[i] ?? '0'] ?? 'transparent' }} />
                      ))}
                      <span className={styles.proposed} style={{ left: `${d.allDay ? 0 : proposedLeft}%`, width: `${Math.min(100, proposedWidth)}%` }} />
                    </div>,
                  ];
                })}
              </div>
            </aside>
          </div>
          )}
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
