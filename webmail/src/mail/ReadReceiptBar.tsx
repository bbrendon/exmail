// "The sender has requested a read receipt" (Outlook on the web's infobar) with Send / Don't send. Shown for a message
// whose receipt is still pending when the user's Settings > Mail > Message handling > Read receipts option is "Ask me
// before sending a response"; "always" sends with the read mark and "never" drops the request (server side,
// crates/ex-webmail/src/receipts.rs). The answer is POST /me/messages/{id}/sendReadReceipt.

import { Button, MessageBar, MessageBarActions, MessageBarBody, makeStyles, tokens } from '@fluentui/react-components';
import { useEffect, useState } from 'react';
import { useApi } from '../api/context';
import type { Message } from '../api/types';
import { useMailViewPrefs } from './viewPrefs';

const useStyles = makeStyles({ bar: { margin: `0 ${tokens.spacingHorizontalL} ${tokens.spacingVerticalS}` } });

/** Whether the bar is shown for a message under the user's option. */
export function asksForReceipt(m: Pick<Message, 'readReceiptPending' | 'isReadReceiptRequested'>, option: 'ask' | 'always' | 'never'): boolean {
  return option === 'ask' && m.readReceiptPending === true && m.isReadReceiptRequested !== false;
}

export function ReadReceiptBar({ message, className }: { message: Message; className?: string }) {
  const styles = useStyles();
  const api = useApi();
  const prefs = useMailViewPrefs();
  const [answered, setAnswered] = useState<string>();
  const [error, setError] = useState<string>();
  useEffect(() => setError(undefined), [message.id]);
  if (!prefs.loaded || answered === message.id || !asksForReceipt(message, prefs.readReceipts)) return null;
  const answer = (send: boolean) => {
    setError(undefined);
    api.request<void>(`/me/messages/${encodeURIComponent(message.id)}/sendReadReceipt`, { method: 'POST', body: { send } }).then(
      () => setAnswered(message.id),
      (e: unknown) => setError(e instanceof Error ? e.message : 'The read receipt could not be sent.'),
    );
  };
  return (
    <MessageBar className={className ?? styles.bar} intent={error ? 'error' : 'info'} role="status" data-testid="read-receipt-bar">
      <MessageBarBody>{error ?? 'The sender has requested a read receipt.'}</MessageBarBody>
      <MessageBarActions>
        <Button size="small" onClick={() => answer(true)}>
          Send
        </Button>
        <Button size="small" onClick={() => answer(false)}>
          Don&apos;t send
        </Button>
      </MessageBarActions>
    </MessageBar>
  );
}
