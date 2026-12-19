// The peek card of an event (Outlook's "event peek"): subject, time, recurrence, location, organizer and attendees,
// the start of the description; for an invitation the Accept / Tentative / Decline buttons; Edit and Delete (an
// organizer's meeting with attendees is cancelled, which tells them).

import {
  Avatar,
  Button,
  Divider,
  Menu,
  MenuButton,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Popover,
  PopoverSurface,
  Text,
  Tooltip,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import {
  Checkmark16Regular,
  Delete20Regular,
  Dismiss16Regular,
  Dismiss20Regular,
  Edit20Regular,
  Location16Regular,
  ArrowRepeatAll16Regular,
  Question16Regular,
  Clock16Regular,
  People16Regular,
} from '@fluentui/react-icons';
import type { ReactElement } from 'react';
import { formatEventTime } from './dates';
import { describeRecurrence } from './recurrence';
import type { ResponseAction, ResponseType, ShownEvent } from './types';

const useStyles = makeStyles({
  surface: { width: '360px', padding: 0, borderRadius: tokens.borderRadiusXLarge, overflow: 'hidden' },
  stripe: { height: '6px' },
  top: { display: 'flex', alignItems: 'flex-start', gap: tokens.spacingHorizontalS, padding: '12px 12px 0 16px' },
  subject: { flex: 1, fontSize: tokens.fontSizeBase500, fontWeight: tokens.fontWeightSemibold, lineHeight: tokens.lineHeightBase500, wordBreak: 'break-word' },
  body: { padding: '8px 16px 12px', display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalS },
  line: { display: 'flex', alignItems: 'flex-start', gap: tokens.spacingHorizontalS, color: tokens.colorNeutralForeground2 },
  preview: { color: tokens.colorNeutralForeground3, whiteSpace: 'pre-wrap', maxHeight: '96px', overflow: 'hidden' },
  actions: { display: 'flex', gap: tokens.spacingHorizontalS, padding: '8px 12px 12px', flexWrap: 'wrap' },
  status: { color: tokens.colorNeutralForeground3, fontStyle: 'italic' },
  people: { listStyle: 'none', margin: 0, padding: 0, display: 'flex', flexDirection: 'column', gap: '2px' },
});

const ATTENDEE_STATUS: Partial<Record<ResponseType, string>> = {
  accepted: 'Accepted',
  tentativelyAccepted: 'Tentative',
  declined: 'Declined',
  none: 'No response',
  notResponded: 'No response',
};

const RESPONSES: { action: ResponseAction; label: string; done: ResponseType; icon: ReactElement }[] = [
  { action: 'accept', label: 'Accept', done: 'accepted', icon: <Checkmark16Regular /> },
  { action: 'tentativelyAccept', label: 'Tentative', done: 'tentativelyAccepted', icon: <Question16Regular /> },
  { action: 'decline', label: 'Decline', done: 'declined', icon: <Dismiss16Regular /> },
];

const RESPONSE_TEXT: Partial<Record<ResponseType, string>> = {
  accepted: 'Accepted',
  tentativelyAccepted: 'Tentatively accepted',
  declined: 'Declined',
};

export interface EventPeekProps {
  shown: ShownEvent;
  target: HTMLElement;
  busy: boolean;
  onClose: () => void;
  onEdit: () => void;
  onDelete: () => void;
  /** `send`: whether the organizer gets a response message. */
  onRespond: (a: ResponseAction, send: boolean) => void;
  onPropose: (a: Exclude<ResponseAction, 'accept'>) => void;
  /** 365: "Add a message" (a response with a comment). */
  onRespondWithMessage?: (a: ResponseAction) => void;
  /** 365: "Cancel with a message" (the organizer's cancellation with a comment). */
  onCancelWithMessage?: () => void;
}

export function EventPeek({ shown, target, busy, onClose, onEdit, onDelete, onRespond, onPropose, onRespondWithMessage, onCancelWithMessage }: EventPeekProps) {
  const styles = useStyles();
  const e = shown.ev;
  const meeting = e.attendees.length > 0;
  const invited = meeting && !e.isOrganizer && !e.readOnly && !e.sharedOwner;
  const response = e.responseStatus?.response;
  const others = e.attendees.filter((a) => a.type !== 'resource');
  return (
    <Popover open positioning={{ target, position: 'after', align: 'top', fallbackPositions: ['before', 'below', 'above'] }} onOpenChange={(_, d) => !d.open && onClose()} withArrow={false} trapFocus>
      <PopoverSurface className={styles.surface} aria-label={e.subject || '(No title)'}>
        <div className={styles.stripe} style={{ backgroundColor: shown.color }} />
        <div className={styles.top}>
          <Text className={styles.subject} as="h2">
            {e.subject || '(No title)'}
          </Text>
          <Tooltip content="Close" relationship="label">
            <Button appearance="subtle" icon={<Dismiss20Regular />} onClick={onClose} />
          </Tooltip>
        </div>
        <div className={styles.body}>
          <div className={styles.line}>
            <Clock16Regular />
            <Text>{formatEventTime(shown.start, shown.end, e.isAllDay)}</Text>
          </div>
          {e.recurrence && (
            <div className={styles.line}>
              <ArrowRepeatAll16Regular />
              <Text>{describeRecurrence(e.recurrence)}</Text>
            </div>
          )}
          {!e.recurrence && e.seriesMasterId && (
            <div className={styles.line}>
              <ArrowRepeatAll16Regular />
              <Text>{e.type === 'exception' ? 'A changed occurrence of a series' : 'An occurrence of a series'}</Text>
            </div>
          )}
          {e.location?.displayName && (
            <div className={styles.line}>
              <Location16Regular />
              <Text>{e.location.displayName}</Text>
            </div>
          )}
          {meeting && (
            <div className={styles.line}>
              <Avatar size={16} name={e.organizer.emailAddress.name || e.organizer.emailAddress.address} />
              <Text>
                {e.isOrganizer ? 'You are the organizer' : `Organizer: ${e.organizer.emailAddress.name || e.organizer.emailAddress.address}`}
              </Text>
            </div>
          )}
          {others.length > 0 && (
            <div className={styles.line}>
              <People16Regular />
              <ul className={styles.people} aria-label="Attendees">
                {others.slice(0, 8).map((a) => (
                  <li key={a.emailAddress.address}>
                    {a.emailAddress.name || a.emailAddress.address}
                    {e.isOrganizer && <span className={styles.status}> ({ATTENDEE_STATUS[a.status?.response ?? 'none'] ?? 'No response'})</span>}
                  </li>
                ))}
                {others.length > 8 && <li>and {others.length - 8} more</li>}
              </ul>
            </div>
          )}
          {e.isCancelled && <Text className={styles.status}>This event was cancelled.</Text>}
          {invited && response && RESPONSE_TEXT[response] && <Text className={styles.status}>{RESPONSE_TEXT[response]}</Text>}
          {e.bodyPreview && <Text className={styles.preview}>{e.bodyPreview}</Text>}
        </div>
        <Divider />
        <div className={styles.actions}>
          {invited && !e.isCancelled && (
            <>
              {RESPONSES.map((r) => (
                <Menu key={r.action}>
                  <MenuTrigger disableButtonEnhancement>
                    <MenuButton size="small" icon={r.icon} disabled={busy} aria-pressed={response === r.done}>
                      {r.label}
                    </MenuButton>
                  </MenuTrigger>
                  <MenuPopover>
                    <MenuList>
                      <MenuItem onClick={() => onRespond(r.action, true)}>Send response now</MenuItem>
                      {onRespondWithMessage && <MenuItem onClick={() => onRespondWithMessage(r.action)}>Add a message</MenuItem>}
                      <MenuItem onClick={() => onRespond(r.action, false)}>Don't send a response</MenuItem>
                      {/* A new time is proposed for a whole meeting, not one occurrence (the server refuses that). */}
                      {r.action !== 'accept' && !e.seriesMasterId && <MenuItem onClick={() => onPropose(r.action as Exclude<ResponseAction, 'accept'>)}>Propose new time</MenuItem>}
                    </MenuList>
                  </MenuPopover>
                </Menu>
              ))}
            </>
          )}
          {!invited && !e.readOnly && (
            <Button size="small" icon={<Edit20Regular />} disabled={busy} onClick={onEdit}>
              Edit
            </Button>
          )}
          {!e.readOnly && e.isOrganizer && meeting && !e.isCancelled && onCancelWithMessage && (
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <MenuButton size="small" icon={<Delete20Regular />} disabled={busy}>
                  Cancel meeting
                </MenuButton>
              </MenuTrigger>
              <MenuPopover>
                <MenuList>
                  <MenuItem onClick={onDelete}>Cancel meeting</MenuItem>
                  <MenuItem onClick={onCancelWithMessage}>Cancel with a message</MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
          )}
          {!e.readOnly && !(e.isOrganizer && meeting && !e.isCancelled && onCancelWithMessage) && (
            <Button size="small" icon={<Delete20Regular />} disabled={busy} onClick={onDelete}>
              {e.isOrganizer && meeting && !e.isCancelled ? 'Cancel meeting' : 'Delete'}
            </Button>
          )}
        </div>
      </PopoverSurface>
    </Popover>
  );
}
