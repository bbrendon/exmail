// "Propose new time": the attendee picks another date and time and answers tentatively or declines with it (the
// organizer gets the proposal with the response).

import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Field,
  Input,
  MessageBar,
  MessageBarBody,
  Select,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { useState } from 'react';
import { HALF_HOURS, atMinutes, formatTime, minutesOfDay, parseDateText, toDateText } from './dates';
import type { ResponseAction } from './types';

const useStyles = makeStyles({
  row: { display: 'flex', gap: tokens.spacingHorizontalS, flexWrap: 'wrap', alignItems: 'flex-end' },
});

export interface ProposeTimeDialogProps {
  action: Exclude<ResponseAction, 'accept'>;
  start: Date;
  end: Date;
  onSend: (start: Date, end: Date) => void;
  onCancel: () => void;
}

export function ProposeTimeDialog({ action, start: s0, end: e0, onSend, onCancel }: ProposeTimeDialogProps) {
  const styles = useStyles();
  const [day, setDay] = useState(toDateText(s0));
  const [from, setFrom] = useState(minutesOfDay(s0));
  const [to, setTo] = useState(Math.min(24 * 60 - 30, minutesOfDay(s0) + Math.max(30, Math.round((e0.getTime() - s0.getTime()) / 60_000))));
  const [error, setError] = useState<string | null>(null);
  const options = (cur: number) => (HALF_HOURS.includes(cur) ? HALF_HOURS : [...HALF_HOURS, cur].sort((a, b) => a - b));
  const base = parseDateText(day) ?? s0;
  const send = () => {
    const d = parseDateText(day);
    if (!d || to <= from) {
      setError("The end time can't be before the start time.");
      return;
    }
    onSend(atMinutes(d, from), atMinutes(d, to));
  };
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onCancel()}>
      <DialogSurface style={{ maxWidth: '480px' }}>
        <DialogBody>
          <DialogTitle>Propose new time</DialogTitle>
          <DialogContent>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <div className={styles.row}>
              <Field label="Date">
                <Input type="date" value={day} onChange={(_, v) => setDay(v.value)} />
              </Field>
              <Field label="Start">
                <Select value={String(from)} onChange={(_, v) => setFrom(Number(v.value))}>
                  {options(from).map((m) => (
                    <option key={m} value={m}>
                      {formatTime(atMinutes(base, m))}
                    </option>
                  ))}
                </Select>
              </Field>
              <Field label="End">
                <Select value={String(to)} onChange={(_, v) => setTo(Number(v.value))}>
                  {options(to).map((m) => (
                    <option key={m} value={m}>
                      {formatTime(atMinutes(base, m))}
                    </option>
                  ))}
                </Select>
              </Field>
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={send}>
              {action === 'decline' ? 'Decline and propose' : 'Tentative and propose'}
            </Button>
            <Button onClick={onCancel}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
