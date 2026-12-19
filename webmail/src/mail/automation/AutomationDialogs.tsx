// The dialogs of Sweep and of the Flag submenu's "Set date".
// 365 locale (owamail runtime, English): Sweep `J9kvxb`, "Sweep messages" `SeuzAe`, "Use Sweep to quickly delete, archive,
// or move unwanted email in your Inbox from a particular sender." `ZQK$d`, "Move all messages from the {0} folder"
// `w1OIUe`, "...and any future messages" `rEcMkc`, "Always keep the latest message and move the rest from the {0}
// folder" `bSZipc`, "Always move messages older than 10 days from the {0} folder" `tDR8Zd`, "Delete all messages from {0}"
// `HNwxwd`, "Flag due date" `C4QKZb`.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Dropdown, Field, Input, Link, Option, Radio, RadioGroup, Text } from '@fluentui/react-components';
import { useState } from 'react';
import type { MailFolder, MessageSummary } from '../../api/types';
import { dateInput, parseDateInput, type FlagDates } from './flagDates';
import type { SweepRequest } from './types';

type What = 'all' | 'keepLatest' | 'olderThan';

export interface SweepChoice extends Omit<SweepRequest, 'sender' | 'folderId'> {}

export function SweepDialog({ message, folder, folders, onClose, onSweep }: { message: MessageSummary | undefined; folder: MailFolder | undefined; folders: MailFolder[]; onClose: () => void; onSweep: (c: SweepChoice) => void }) {
  const sender = message?.from?.emailAddress;
  const deleted = folders.find((f) => f.wellKnownName === 'deleteditems');
  const archive = folders.find((f) => f.wellKnownName === 'archive');
  // 365 (`zCcHxb` "For messages from:", `An_N3c` "Move to: "): the sender read-only, the radios, then the destination folder
  // (default Deleted Items); Deleted Items is the Delete action, Archive the Archive action, any other folder a move.
  const [dest, setDest] = useState<string>(deleted?.id ?? '');
  const [mode, setMode] = useState<What>('all');
  const [always, setAlways] = useState(false);
  const where = folder?.displayName ?? 'Inbox';
  const targets = [...(deleted ? [deleted] : []), ...(archive ? [archive] : []), ...folders.filter((f) => f.id !== folder?.id && f.id !== deleted?.id && f.id !== archive?.id)];
  const target = targets.find((f) => f.id === dest) ?? deleted;
  const what: 'delete' | 'archive' | 'move' = target && target.id === deleted?.id ? 'delete' : target && target.id === archive?.id ? 'archive' : 'move';
  const ok = !!sender?.address && (what !== 'move' || !!target);
  const pick = (m: What, a: boolean) => (setMode(m), setAlways(a));
  const value = `${mode}:${always}`;
  return (
    <Dialog open={!!message} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface data-testid="sweep-dialog" style={{ maxWidth: 520 }}>
        <DialogBody>
          <DialogTitle>Sweep messages</DialogTitle>
          <DialogContent>
            <Text block style={{ marginBottom: 12 }}>
              Use Sweep to quickly delete, archive, or move unwanted email in your Inbox from a particular sender.
            </Text>
            <Text block weight="semibold">
              For messages from:
            </Text>
            <Text block style={{ marginBottom: 8 }}>{sender ? `${sender.name || sender.address} (${sender.address})` : ''}</Text>
            <RadioGroup
              value={value}
              onChange={(_, d) => {
                const [m, a] = d.value.split(':');
                pick(m as What, a === 'true');
              }}
            >
              <Radio value="all:false" label={`Move all messages from the ${where} folder`} />
              <Radio value="all:true" label={`Move all messages from the ${where} folder and any future messages`} />
              <Radio value="keepLatest:true" label={`Always keep the latest message and move the rest from the ${where} folder`} />
              <Radio value="olderThan:true" label={`Always move messages older than 10 days from the ${where} folder`} />
            </RadioGroup>
            <Field label="Move to:" style={{ marginTop: 12 }}>
              <Dropdown aria-label="Move to" value={target?.displayName ?? ''} selectedOptions={target ? [target.id] : []} onOptionSelect={(_, d) => setDest(d.optionValue ?? '')}>
                {targets.map((f) => (
                  <Option key={f.id} value={f.id}>
                    {f.displayName}
                  </Option>
                ))}
              </Dropdown>
            </Field>
          </DialogContent>
          <DialogActions>
            <Button
              appearance="primary"
              disabled={!ok}
              onClick={() => onSweep({ action: what, destinationId: what === 'move' ? target?.id : undefined, mode, days: 10, keep: 1, always })}
            >
              OK
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Flag > Set date: the follow-up start and due dates (365: "Flag start time", "Flag due date"). */
export function FlagDateDialog({ open, count, onClose, onSet }: { open: boolean; count: number; onClose: () => void; onSet: (d: FlagDates) => void }) {
  const [start, setStart] = useState(dateInput(new Date()));
  const [due, setDue] = useState(dateInput(new Date()));
  const s = parseDateInput(start);
  const d = parseDateInput(due);
  const bad = !d || (!!s && d < s);
  return (
    <Dialog open={open} onOpenChange={(_, x) => !x.open && onClose()}>
      <DialogSurface data-testid="flag-date-dialog" style={{ maxWidth: 380 }}>
        <DialogBody>
          <DialogTitle>Set date</DialogTitle>
          <DialogContent>
            <Field label="Start date">
              <Input type="date" value={start} onChange={(_, x) => setStart(x.value)} aria-label="Start date" />
            </Field>
            <Field label="Flag due date" style={{ marginTop: 8 }} validationMessage={bad ? 'The due date can not be before the start date.' : undefined}>
              <Input type="date" value={due} onChange={(_, x) => setDue(x.value)} aria-label="Due date" />
            </Field>
            <Text size={200} block style={{ marginTop: 8 }}>
              {count === 1 ? 'Flag this message for follow-up.' : `Flag these ${count} messages for follow-up.`}
            </Text>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={bad} onClick={() => onSet({ start: s, due: d })}>
              Save
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Flag > Add reminder: when the reminder of the flagged message goes off (365 `e5heHc`, "Reminder date" `RGwlP`, "Reminder time" `i2iVEc`). */
export function ReminderDialog({ open, count, onClose, onSet }: { open: boolean; count: number; onClose: () => void; onSet: (at: Date) => void }) {
  const [date, setDate] = useState(dateInput(new Date()));
  const [time, setTime] = useState('09:00');
  const d = parseDateInput(date);
  const m = /^(\d{2}):(\d{2})$/.exec(time);
  const at = d && m ? new Date(d.getFullYear(), d.getMonth(), d.getDate(), Number(m[1]), Number(m[2])) : undefined;
  return (
    <Dialog open={open} onOpenChange={(_, x) => !x.open && onClose()}>
      <DialogSurface data-testid="reminder-dialog" style={{ maxWidth: 380 }}>
        <DialogBody>
          <DialogTitle>Add reminder</DialogTitle>
          <DialogContent>
            <Field label="Reminder date">
              <Input type="date" value={date} onChange={(_, x) => setDate(x.value)} aria-label="Reminder date" />
            </Field>
            <Field label="Reminder time" style={{ marginTop: 8 }}>
              <Input type="time" value={time} onChange={(_, x) => setTime(x.value)} aria-label="Reminder time" />
            </Field>
            <Text size={200} block style={{ marginTop: 8 }}>
              {count === 1 ? 'Remind me about this message.' : `Remind me about these ${count} messages.`}
            </Text>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!at} onClick={() => at && onSet(at)}>
              Save
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Rules > Create rule: 365's small "Create a rule" dialog (`q2Qmue`, "Always move messages from {0} to this folder:" `T6VQ9d`, "More options"). */
export function CreateRuleDialog({ message, folders, onClose, onCreate, onMore }: { message: MessageSummary | undefined; folders: MailFolder[]; onClose: () => void; onCreate: (folder: MailFolder) => void; onMore: () => void }) {
  const sender = message?.from?.emailAddress;
  const [dest, setDest] = useState('');
  const target = folders.find((f) => f.id === dest);
  return (
    <Dialog open={!!message} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface data-testid="create-rule-dialog" style={{ maxWidth: 460 }}>
        <DialogBody>
          <DialogTitle>Create a rule</DialogTitle>
          <DialogContent>
            <Field label={`Always move messages from ${sender?.address ?? ''} to this folder:`}>
              <Dropdown aria-label="Folder" placeholder="Select a folder" value={target?.displayName ?? ''} selectedOptions={dest ? [dest] : []} onOptionSelect={(_, d) => setDest(d.optionValue ?? '')}>
                {folders.map((f) => (
                  <Option key={f.id} value={f.id}>
                    {f.displayName}
                  </Option>
                ))}
              </Dropdown>
            </Field>
            <Link as="button" style={{ marginTop: 12 }} onClick={onMore}>
              More options
            </Link>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!target || !sender?.address} onClick={() => target && onCreate(target)}>
              OK
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
