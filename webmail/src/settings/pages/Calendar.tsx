// Settings > Calendar: View, Events and invitations, Shared calendars, Work hours and location (365's pages that Exchange
// backs: owa.consolidated.mail.runtime "Events and invitations", "Default reminder", "Share this calendar"). Each page loads
// only what it shows; while it reads, the page shows the "Loading..." spinner at once (§7.28).

import { Button, Checkbox, Dropdown, Field, Option, Spinner, Switch, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Delete20Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import { useApi } from '../../api/context';
import { CalendarApi } from '../../calendar/api';
import { TIME_SCALES, setTimeScaleOverride, timeScaleLabel, timeScaleOverride } from '../../calendar/dates';
import { ROLE_LABEL } from '../../calendar/CalendarDialogs';
import type { Calendar, CalendarPermission, SharedCalendar, SharingRole } from '../../calendar/types';
import { DAY_NAMES, type DayName, type SettingsApi } from '../api';
import { takePage } from '../pageCache';
import { Hint, Page, SectionHeading, usePageState } from '../parts';

const useStyles = makeStyles({
  days: { display: 'flex', flexWrap: 'wrap', gap: '4px 12px', marginBottom: '8px' },
  row: { display: 'flex', gap: '12px', flexWrap: 'wrap', marginBottom: '12px' },
  person: { display: 'flex', alignItems: 'center', gap: '8px', minHeight: '36px' },
  who: { flex: 1, minWidth: 0 },
  sub: { color: tokens.colorNeutralForeground3 },
});

const LABEL: Record<DayName, string> = {
  sunday: 'Sunday',
  monday: 'Monday',
  tuesday: 'Tuesday',
  wednesday: 'Wednesday',
  thursday: 'Thursday',
  friday: 'Friday',
  saturday: 'Saturday',
};

/** Half-hour steps of a day, `HH:MM`. */
const TIMES = Array.from({ length: 48 }, (_, i) => `${String(Math.floor(i / 2)).padStart(2, '0')}:${i % 2 ? '30' : '00'}`);

function timeLabel(hhmm: string): string {
  const [h, m] = hhmm.split(':').map(Number);
  return `${h % 12 || 12}:${String(m).padStart(2, '0')} ${h < 12 ? 'AM' : 'PM'}`;
}

/** Shown at once while a Calendar page reads its settings, like the other pages (parts.tsx Page: Spinner "Loading..."). */
function FormSkeleton() {
  return <Spinner size="small" label="Loading..." />;
}

/** View: first day of the week and the time scale (`MailboxCalendarConfiguration.WeekStartDay`, `HourIncrement`). */
export function CalendarViewPage({ api, onSaved }: { api: SettingsApi; onSaved: () => void }) {
  const styles = useStyles();
  const state = usePageState(
    () => takePage(api, 'calendar'),
    async (v) => {
      const out = await api.updatePage('calendar', { firstDayOfWeek: v.firstDayOfWeek, timeScale: v.timeScale, showWeekNumbers: v.showWeekNumbers === true });
      onSaved();
      return out;
    },
  );
  const v = state.value;
  const [scale, setScale] = useState(timeScaleOverride());
  return (
    <Page title="View" state={state} skeleton={<FormSkeleton />}>
      {v && (
        <>
          <SectionHeading>Calendar appearance</SectionHeading>
          <div className={styles.row}>
            <Field label="Show the first day of the week as">
              <Dropdown value={LABEL[v.firstDayOfWeek]} selectedOptions={[v.firstDayOfWeek]} onOptionSelect={(_, d) => d.optionValue && state.set({ firstDayOfWeek: d.optionValue as DayName })}>
                {DAY_NAMES.map((d) => (
                  <Option key={d} value={d}>
                    {LABEL[d]}
                  </Option>
                ))}
              </Dropdown>
            </Field>
            <Field label="Time scale">
              {/* The same choices as the ribbon's View > Time scale; 5, 6, 10 and 60 minutes are kept in the browser (calendar/dates.ts). */}
              <Dropdown
                value={timeScaleLabel(scale ?? v.timeScale)}
                selectedOptions={[String(scale ?? v.timeScale)]}
                onOptionSelect={(_, d) => {
                  const n = Number(d.optionValue);
                  if (!TIME_SCALES.includes(n as (typeof TIME_SCALES)[number])) return;
                  if (n === 15 || n === 30) {
                    setTimeScaleOverride(null);
                    setScale(undefined);
                    state.set({ timeScale: n });
                  } else {
                    setTimeScaleOverride(n);
                    setScale(n);
                    onSaved();
                  }
                }}
              >
                {TIME_SCALES.map((n) => (
                  <Option key={n} value={String(n)}>
                    {timeScaleLabel(n)}
                  </Option>
                ))}
              </Dropdown>
            </Field>
          </div>
          {/* owa.consolidated.mail.runtime "Show week numbers" (xus26b): numbers in the date picker and the month view. */}
          <Switch label="Show week numbers" checked={v.showWeekNumbers === true} onChange={(_, d) => state.set({ showWeekNumbers: d.checked })} />
        </>
      )}
    </Page>
  );
}

const REMINDER_CHOICES = [0, 5, 10, 15, 30, 60, 120, 240, 480, 720, 1440, 2880, 10080];
const DURATION_CHOICES = [15, 30, 45, 60, 90, 120];

function minutesLabel(m: number): string {
  if (m === 0) return 'At time of event';
  if (m % 10080 === 0) return `${m / 10080} week${m === 10080 ? '' : 's'} before`;
  if (m % 1440 === 0) return `${m / 1440} day${m === 1440 ? '' : 's'} before`;
  if (m % 60 === 0) return `${m / 60} hour${m === 60 ? '' : 's'} before`;
  return `${m} minutes before`;
}

function durationLabel(m: number): string {
  return m % 60 === 0 ? `${m / 60} hour${m === 60 ? '' : 's'}` : `${m} minutes`;
}

/** Events and invitations: reminders and the length of a new event (`EnableReminders`, `ReminderSoundEnabled`,
 *  `DefaultReminderTime`, `DefaultMeetingDuration` of `MailboxCalendarConfiguration`). */
export function EventsInvitationsPage({ api, onSaved }: { api: SettingsApi; onSaved: () => void }) {
  const state = usePageState(
    () => takePage(api, 'calendar'),
    async (v) => {
      const out = await api.updatePage('calendar', {
        remindersEnabled: v.remindersEnabled,
        reminderSoundEnabled: v.reminderSoundEnabled,
        defaultReminderMinutes: v.defaultReminderMinutes,
        defaultMeetingDuration: v.defaultMeetingDuration,
      });
      onSaved();
      return out;
    },
  );
  const v = state.value;
  const reminder = v?.defaultReminderMinutes ?? 15;
  const duration = v?.defaultMeetingDuration ?? 30;
  return (
    <Page title="Events and invitations" state={state} skeleton={<FormSkeleton />}>
      {v && (
        <>
          <SectionHeading>Event reminders</SectionHeading>
          <Switch label="Show reminders for events" checked={v.remindersEnabled !== false} onChange={(_, d) => state.set({ remindersEnabled: d.checked })} />
          <Switch label="Play a sound when a reminder comes up" checked={v.reminderSoundEnabled !== false} disabled={v.remindersEnabled === false} onChange={(_, d) => state.set({ reminderSoundEnabled: d.checked })} />
          <Field label="Default reminder" style={{ marginTop: 12, maxWidth: 280 }}>
            <Dropdown value={minutesLabel(reminder)} selectedOptions={[String(reminder)]} onOptionSelect={(_, d) => d.optionValue && state.set({ defaultReminderMinutes: Number(d.optionValue) })}>
              {(REMINDER_CHOICES.includes(reminder) ? REMINDER_CHOICES : [...REMINDER_CHOICES, reminder].sort((a, b) => a - b)).map((m) => (
                <Option key={m} value={String(m)}>
                  {minutesLabel(m)}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <SectionHeading>New events</SectionHeading>
          <Field label="Default length" style={{ maxWidth: 280 }}>
            <Dropdown value={durationLabel(duration)} selectedOptions={[String(duration)]} onOptionSelect={(_, d) => d.optionValue && state.set({ defaultMeetingDuration: Number(d.optionValue) })}>
              {(DURATION_CHOICES.includes(duration) ? DURATION_CHOICES : [...DURATION_CHOICES, duration].sort((a, b) => a - b)).map((m) => (
                <Option key={m} value={String(m)}>
                  {durationLabel(m)}
                </Option>
              ))}
            </Dropdown>
          </Field>
        </>
      )}
    </Page>
  );
}

/** Shared calendars: who your calendars are shared with (Exchange's folder permissions) and the calendars of others you added. */
export function SharedCalendarsPage() {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new CalendarApi(client), [client]);
  const [calendars, setCalendars] = useState<Calendar[] | null>(null);
  const [id, setId] = useState('');
  const [perms, setPerms] = useState<CalendarPermission[] | null>(null);
  const [others, setOthers] = useState<SharedCalendar[] | null>(null);
  const [error, setError] = useState<string>();
  useEffect(() => {
    api.calendars().then(
      (c) => {
        setCalendars(c);
        setId(c.find((x) => x.isDefaultCalendar)?.id ?? c[0]?.id ?? '');
      },
      (e: Error) => setError(e.message),
    );
    api.sharedCalendars().then(setOthers, () => setOthers([]));
  }, [api]);
  useEffect(() => {
    if (!id) return;
    setPerms(null);
    api.permissions(id).then(setPerms, (e: Error) => (setError(e.message), setPerms([])));
  }, [api, id]);
  const cal = calendars?.find((c) => c.id === id);
  const allowed: SharingRole[] = cal?.isDefaultCalendar ? ['freeBusyRead', 'limitedRead', 'read', 'write'] : ['read', 'write'];
  const change = (address: string, role: SharingRole) => api.changeSharing(id, address, role).then(() => api.permissions(id)).then(setPerms, (e: Error) => setError(e.message));
  const stop = (address: string) => api.stopSharing(id, address).then(() => api.permissions(id)).then(setPerms, (e: Error) => setError(e.message));
  return (
    <Page title="Shared calendars" noFooter>
      {error && <Hint>{error}</Hint>}
      <SectionHeading>Share your calendar</SectionHeading>
      <Hint>Choose who can see your calendar, and how much of it. To add people, use Share calendar in the calendar.</Hint>
      {calendars === null ? (
        <FormSkeleton />
      ) : (
        <>
          <Field label="Calendar" style={{ maxWidth: 320 }}>
            <Dropdown value={cal?.name ?? ''} selectedOptions={[id]} onOptionSelect={(_, d) => d.optionValue && setId(d.optionValue)}>
              {calendars.map((c) => (
                <Option key={c.id} value={c.id}>
                  {c.name}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <div role="list" aria-label="People with access" style={{ marginTop: 8 }}>
            {perms === null && <FormSkeleton />}
            {perms?.length === 0 && <Text className={styles.sub}>This calendar is not shared with anyone.</Text>}
            {perms?.map((p) => (
              <div key={p.id} className={styles.person} role="listitem">
                <div className={styles.who}>
                  <Text>{p.emailAddress.name || p.emailAddress.address}</Text>
                  <br />
                  <Text size={200} className={styles.sub}>
                    {p.emailAddress.address}
                  </Text>
                </div>
                <Dropdown aria-label={`Permissions of ${p.emailAddress.name || p.emailAddress.address}`} value={ROLE_LABEL[p.role]} selectedOptions={[p.role]} onOptionSelect={(_, d) => d.optionValue && void change(p.id, d.optionValue as SharingRole)}>
                  {allowed.map((r) => (
                    <Option key={r} value={r}>
                      {ROLE_LABEL[r]}
                    </Option>
                  ))}
                </Dropdown>
                <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Stop sharing with ${p.emailAddress.name || p.emailAddress.address}`} onClick={() => void stop(p.id)} />
              </div>
            ))}
          </div>
        </>
      )}
      <SectionHeading>Calendars shared with you</SectionHeading>
      {others === null ? (
        <FormSkeleton />
      ) : others.length === 0 ? (
        <Text className={styles.sub}>You have not added anyone's calendar. Use Add calendar, then Add from directory, in the calendar.</Text>
      ) : (
        <div role="list" aria-label="Calendars shared with you">
          {others.map((o) => (
            <div key={o.id} className={styles.person} role="listitem">
              <div className={styles.who}>
                <Text>{o.name}</Text>
                <br />
                <Text size={200} className={styles.sub}>
                  {o.owner.address}
                </Text>
              </div>
              <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Remove ${o.name}`} onClick={() => void api.removeSharedCalendar(o.id).then(() => setOthers((l) => (l ?? []).filter((x) => x.id !== o.id)))} />
            </div>
          ))}
        </div>
      )}
    </Page>
  );
}

interface Hours {
  daysOfWeek: DayName[];
  start: string;
  end: string;
  timeZone: string;
}

/** Work hours and location: the working hours of the mailbox (the WorkHours message of the Calendar folder, read by the
 *  Scheduling assistant and by Outlook); the location part of 365's page needs its cloud features. */
export function WorkHoursPage({ api, onSaved }: { api: SettingsApi; onSaved: () => void }) {
  const styles = useStyles();
  const toHours = (s: Awaited<ReturnType<SettingsApi['mailboxSettings']>>): Hours => ({ daysOfWeek: s.workingHours.daysOfWeek, start: s.workingHours.startTime.slice(0, 5), end: s.workingHours.endTime.slice(0, 5), timeZone: s.workingHours.timeZone.name });
  const state = usePageState<Hours>(
    async () => toHours(await api.mailboxSettings()),
    async (v) => {
      const s = await api.updateMailboxSettings({ workingHours: { daysOfWeek: v.daysOfWeek, startTime: `${v.start}:00.0000000`, endTime: `${v.end}:00.0000000`, timeZone: { name: v.timeZone } } });
      onSaved();
      return toHours(s);
    },
  );
  const v = state.value;
  const startOk = v ? v.start < v.end : true;
  return (
    <Page title="Work hours and location" state={state} skeleton={<FormSkeleton />}>
      {v && (
        <>
          <SectionHeading id="work-days">Meeting hours</SectionHeading>
          <Hint>Show my work week as</Hint>
          <div className={styles.days} role="group" aria-labelledby="work-days">
            {DAY_NAMES.map((d) => (
              <Checkbox
                key={d}
                label={LABEL[d].slice(0, 3)}
                aria-label={LABEL[d]}
                checked={v.daysOfWeek.includes(d)}
                onChange={(_, c) => state.set({ daysOfWeek: DAY_NAMES.filter((x) => (x === d ? c.checked === true : v.daysOfWeek.includes(x))) })}
              />
            ))}
          </div>
          <div className={styles.row}>
            <Field label="Start time">
              <Dropdown value={timeLabel(v.start)} selectedOptions={[v.start]} onOptionSelect={(_, d) => d.optionValue && state.set({ start: d.optionValue })} listbox={{ style: { maxHeight: 280 } }}>
                {TIMES.map((t) => (
                  <Option key={t} value={t}>
                    {timeLabel(t)}
                  </Option>
                ))}
              </Dropdown>
            </Field>
            <Field label="End time" validationMessage={startOk ? undefined : 'The end time must be after the start time.'}>
              <Dropdown value={timeLabel(v.end)} selectedOptions={[v.end]} onOptionSelect={(_, d) => d.optionValue && state.set({ end: d.optionValue })} listbox={{ style: { maxHeight: 280 } }}>
                {TIMES.map((t) => (
                  <Option key={t} value={t}>
                    {timeLabel(t)}
                  </Option>
                ))}
              </Dropdown>
            </Field>
          </div>
        </>
      )}
    </Page>
  );
}
