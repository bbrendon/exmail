// The calendar's dialogs: Share calendar, Add calendar (from the directory, a new blank one), Rename calendar, Filter and
// the message that goes with a response or a cancellation (365: "Add a message", "Cancel with a message").
// Strings are 365's (owa.consolidated.mail.runtime: "Share this calendar", "Can view when I'm busy", "Can view titles and
// locations", "Can view all details", "Can edit", "Add from directory", "Create blank calendar", "Filter by {0}").

import {
  Button,
  Checkbox,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Dropdown,
  Field,
  Input,
  MessageBar,
  MessageBarBody,
  Option,
  Radio,
  RadioGroup,
  Spinner,
  Text,
  Textarea,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Delete20Regular } from '@fluentui/react-icons';
import { useEffect, useState } from 'react';
import type { EmailAddress } from '../api/types';
import { PeoplePicker } from '../people/PeoplePicker';
import type { CalendarApi } from './api';
import { KIND_LABEL, NO_FILTER, SHOW_AS_LABEL, type CalendarFilter, type EventKindFilter } from './filter';
import type { Calendar, CalendarPermission, SharingRole } from './types';

export const ROLE_LABEL: Record<SharingRole, string> = {
  freeBusyRead: "Can view when I'm busy",
  limitedRead: 'Can view titles and locations',
  read: 'Can view all details',
  write: 'Can edit',
};

const useStyles = makeStyles({
  people: { display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalXS, marginTop: tokens.spacingVerticalM },
  person: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, minHeight: '36px' },
  who: { flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' },
  sub: { color: tokens.colorNeutralForeground3 },
  add: { display: 'flex', gap: tokens.spacingHorizontalS, alignItems: 'flex-end', marginTop: tokens.spacingVerticalS },
  grow: { flex: 1 },
  group: { marginTop: tokens.spacingVerticalM },
});

function errorOf(e: unknown): string {
  return e instanceof Error ? e.message : 'Something went wrong. Try again later.';
}

/** Share calendar: who has what on a calendar of the user (the folder's permission table). */
export function ShareDialog({ api, calendars, initialId, onClose }: { api: CalendarApi; calendars: Calendar[]; initialId: string; onClose: () => void }) {
  const styles = useStyles();
  const [id, setId] = useState(initialId);
  const [list, setList] = useState<CalendarPermission[] | null>(null);
  const [people, setPeople] = useState<EmailAddress[]>([]);
  const [role, setRole] = useState<SharingRole>('freeBusyRead');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const cal = calendars.find((c) => c.id === id);
  const allowed: SharingRole[] = cal?.isDefaultCalendar ? ['freeBusyRead', 'limitedRead', 'read', 'write'] : ['read', 'write'];
  useEffect(() => {
    if (!allowed.includes(role)) setRole('read');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id]);
  useEffect(() => {
    let live = true;
    setList(null);
    api.permissions(id).then(
      (l) => live && setList(l),
      (e) => live && (setError(errorOf(e)), setList([])),
    );
    return () => {
      live = false;
    };
  }, [api, id]);
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      setList(await api.permissions(id));
    } catch (e) {
      setError(errorOf(e));
    } finally {
      setBusy(false);
    }
  };
  const invite = () =>
    run(async () => {
      for (const p of people) await api.share(id, p.address, role);
      setPeople([]);
    });
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '520px' }} aria-label="Share calendar">
        <DialogBody>
          <DialogTitle>Share calendar</DialogTitle>
          <DialogContent>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <Field label="Calendar">
              <Dropdown value={cal?.name ?? ''} selectedOptions={[id]} onOptionSelect={(_, d) => d.optionValue && setId(d.optionValue)}>
                {calendars.map((c) => (
                  <Option key={c.id} value={c.id}>
                    {c.name}
                  </Option>
                ))}
              </Dropdown>
            </Field>
            <div className={styles.add}>
              <div className={styles.grow}>
                <PeoplePicker label="Share with" placeholder="Share with" value={people} onChange={setPeople} />
              </div>
              <Field label="Permissions">
                <Dropdown value={ROLE_LABEL[role]} selectedOptions={[role]} onOptionSelect={(_, d) => d.optionValue && setRole(d.optionValue as SharingRole)}>
                  {allowed.map((r) => (
                    <Option key={r} value={r}>
                      {ROLE_LABEL[r]}
                    </Option>
                  ))}
                </Dropdown>
              </Field>
              <Button appearance="primary" disabled={busy || people.length === 0} onClick={() => void invite()}>
                Share
              </Button>
            </div>
            <div className={styles.people} role="list" aria-label="People with access">
              {list === null && <Spinner size="tiny" label="Loading..." />}
              {list?.length === 0 && <Text className={styles.sub}>This calendar is not shared with anyone.</Text>}
              {list?.map((p) => (
                <div key={p.id} className={styles.person} role="listitem">
                  <div className={styles.who}>
                    <Text>{p.emailAddress.name || p.emailAddress.address}</Text>
                    <Text size={200} className={styles.sub}>
                      {p.emailAddress.address}
                    </Text>
                  </div>
                  <Dropdown
                    aria-label={`Permissions of ${p.emailAddress.name || p.emailAddress.address}`}
                    value={ROLE_LABEL[p.role]}
                    selectedOptions={[p.role]}
                    disabled={busy}
                    onOptionSelect={(_, d) => d.optionValue && d.optionValue !== p.role && void run(() => api.changeSharing(id, p.id, d.optionValue as SharingRole).then(() => undefined))}
                  >
                    {allowed.map((r) => (
                      <Option key={r} value={r}>
                        {ROLE_LABEL[r]}
                      </Option>
                    ))}
                  </Dropdown>
                  <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Stop sharing with ${p.emailAddress.name || p.emailAddress.address}`} disabled={busy} onClick={() => void run(() => api.stopSharing(id, p.id))} />
                </div>
              ))}
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={onClose}>
              Done
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Add calendar > Add from directory: another person's calendar, as far as they shared it. */
export function AddFromDirectoryDialog({ api, onAdded, onClose }: { api: CalendarApi; onAdded: () => void; onClose: () => void }) {
  const [people, setPeople] = useState<EmailAddress[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      for (const p of people) await api.addSharedCalendar(p.address);
      onAdded();
      onClose();
    } catch (e) {
      setError(errorOf(e));
      setBusy(false);
    }
  };
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '460px' }} aria-label="Add from directory">
        <DialogBody>
          <DialogTitle>Add from directory</DialogTitle>
          <DialogContent>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <Field label="Search the directory for a person or a room">
              <PeoplePicker label="Person" placeholder="Search for a name or an email address" value={people} onChange={setPeople} />
            </Field>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={busy || people.length === 0} onClick={() => void add()}>
              Add
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Create blank calendar / Rename calendar. */
export function CalendarNameDialog({ title, initial, confirm, onConfirm, onClose }: { title: string; initial: string; confirm: string; onConfirm: (name: string) => Promise<void>; onClose: () => void }) {
  const [name, setName] = useState(initial);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const ok = name.trim().length > 0 && name.trim().length <= 255 && !/[\\/]/.test(name);
  const go = async () => {
    setBusy(true);
    setError(null);
    try {
      await onConfirm(name.trim());
      onClose();
    } catch (e) {
      setError(errorOf(e));
      setBusy(false);
    }
  };
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '420px' }} aria-label={title}>
        <DialogBody>
          <DialogTitle>{title}</DialogTitle>
          <DialogContent>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <Field label="Name">
              <Input value={name} maxLength={255} autoFocus onChange={(_, d) => setName(d.value)} onKeyDown={(e) => e.key === 'Enter' && ok && !busy && void go()} />
            </Field>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!ok || busy} onClick={() => void go()}>
              {confirm}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

const SHOW_AS_VALUES = ['free', 'tentative', 'busy', 'oof', 'workingElsewhere'];

/** Filter: which events the views show (client side; see filter.ts). */
export function FilterDialog({ value, categories, onApply, onClose }: { value: CalendarFilter; categories: string[]; onApply: (f: CalendarFilter) => void; onClose: () => void }) {
  const styles = useStyles();
  const [f, setF] = useState(value);
  const toggle = (list: string[], v: string, on: boolean) => (on ? [...list, v] : list.filter((x) => x !== v));
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '460px' }} aria-label="Filter">
        <DialogBody>
          <DialogTitle>Filter</DialogTitle>
          <DialogContent style={{ maxHeight: '60vh', overflowY: 'auto' }}>
            <Field label="Filter by events">
              <RadioGroup value={f.kind} onChange={(_, d) => setF({ ...f, kind: d.value as EventKindFilter })}>
                {(Object.keys(KIND_LABEL) as EventKindFilter[]).map((k) => (
                  <Radio key={k} value={k} label={KIND_LABEL[k]} />
                ))}
              </RadioGroup>
            </Field>
            <Field className={styles.group} label="Filter by Show as">
              {SHOW_AS_VALUES.map((v) => (
                <Checkbox key={v} label={SHOW_AS_LABEL[v]} checked={f.showAs.includes(v)} onChange={(_, d) => setF({ ...f, showAs: toggle(f.showAs, v, d.checked === true) })} />
              ))}
            </Field>
            <Field className={styles.group} label="Filter by recurrence">
              <RadioGroup value={f.recurrence} onChange={(_, d) => setF({ ...f, recurrence: d.value as CalendarFilter['recurrence'] })}>
                <Radio value="any" label="All events" />
                <Radio value="single" label="Single events" />
                <Radio value="series" label="Recurring events" />
              </RadioGroup>
            </Field>
            <Field className={styles.group} label="Filter by sensitivity">
              <RadioGroup value={f.sensitivity} onChange={(_, d) => setF({ ...f, sensitivity: d.value as CalendarFilter['sensitivity'] })}>
                <Radio value="any" label="All events" />
                <Radio value="private" label="Private" />
                <Radio value="notPrivate" label="Not private" />
              </RadioGroup>
            </Field>
            {categories.length > 0 && (
              <Field className={styles.group} label="Filter by category">
                {categories.map((c) => (
                  <Checkbox key={c} label={c} checked={f.categories.includes(c)} onChange={(_, d) => setF({ ...f, categories: toggle(f.categories, c, d.checked === true) })} />
                ))}
              </Field>
            )}
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={() => onApply(f)}>
              Apply
            </Button>
            <Button onClick={() => setF(NO_FILTER)}>Clear filter</Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** A message with a response ("Add a message") or a cancellation ("Cancel with a message"). */
export function MessageDialog({ title, confirm, onSend, onClose }: { title: string; confirm: string; onSend: (message: string) => void; onClose: () => void }) {
  const [text, setText] = useState('');
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '460px' }} aria-label={title}>
        <DialogBody>
          <DialogTitle>{title}</DialogTitle>
          <DialogContent>
            <Field label="Add a message (optional)">
              <Textarea value={text} maxLength={5000} rows={6} resize="vertical" autoFocus onChange={(_, d) => setText(d.value)} />
            </Field>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={() => onSend(text.trim())}>
              {confirm}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
