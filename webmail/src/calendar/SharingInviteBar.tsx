// The bar of a calendar sharing invitation (class IPM.Sharing, the message `POST /me/calendars/{id}/calendarPermissions` sends,
// crates/ex-webmail/src/sharing.rs): "Accept and view calendar". adds the sender's calendar to Other calendars (`POST /me/sharedCalendars`).

import { Button, MessageBar, MessageBarActions, MessageBarBody, makeStyles, tokens } from '@fluentui/react-components';
import { useEffect, useState } from 'react';
import { useApi } from '../api/context';
import type { Message } from '../api/types';
import { CalendarApi } from './api';

const useStyles = makeStyles({ bar: { margin: `0 ${tokens.spacingHorizontalL} ${tokens.spacingVerticalS}` } });

/** A sharing message (`IPM.Sharing`, `IPM.Sharing.*`) with a sender to add. */
export function isSharingInvitation(m: Pick<Message, 'itemClass' | 'from' | 'isDraft'>): boolean {
  const c = (m.itemClass ?? '').toLowerCase();
  return (c === 'ipm.sharing' || c.startsWith('ipm.sharing.')) && !m.isDraft && !!m.from?.emailAddress.address;
}

export function SharingInviteBar({ message, className }: { message: Message; className?: string }) {
  const styles = useStyles();
  const api = useApi();
  const [state, setState] = useState<{ id: string; text: string; error: boolean } | null>(null);
  useEffect(() => setState(null), [message.id]);
  if (!isSharingInvitation(message)) return null;
  const who = message.from?.emailAddress.name || message.from?.emailAddress.address || '';
  const accept = () => {
    new CalendarApi(api).addSharedCalendar(message.from!.emailAddress.address).then(
      () => setState({ id: message.id, text: `${who}'s calendar was added to Other calendars.`, error: false }),
      (e: unknown) => setState({ id: message.id, text: e instanceof Error ? e.message : 'The calendar could not be added.', error: true }),
    );
  };
  const done = state?.id === message.id && !state.error;
  return (
    <MessageBar className={className ?? styles.bar} intent={state?.error ? 'error' : done ? 'success' : 'info'} role="status" data-testid="sharing-invite-bar">
      <MessageBarBody>{state?.id === message.id ? state.text : `${who} has invited you to view their calendar.`}</MessageBarBody>
      {!done && (
        <MessageBarActions>
          <Button size="small" appearance="primary" onClick={accept}>
            Accept and view calendar
          </Button>
        </MessageBarActions>
      )}
    </MessageBar>
  );
}
