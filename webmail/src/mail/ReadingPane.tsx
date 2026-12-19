// The reading pane: subject, sender, recipients, date, the toolbar, attachments and the filtered body in a
// sandboxed iframe (srcdoc; no scripts, no same-origin access, links open in a new window).

import {
  Avatar,
  Button,
  MessageBar,
  MessageBarBody,
  Spinner,
  Text,
  Toolbar,
  ToolbarButton,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import {
  ArrowDown20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  ArrowUp20Regular,
  Dismiss20Regular,
  Document20Regular,
  MailRead48Regular,
} from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import { useApi } from '../api/context';
import type { Message, MessagePatch, MessageSummary, Recipient } from '../api/types';
import type { ThemeName } from '../theme';
import { FONT_FAMILY } from '../theme';
import { bodyDocument } from './body';
import { CategoryPills } from './categories/CategoryPills';
import { useMasterCategories } from './categories/store';
import { MoreActionsMenu, type MessageActions } from './MessageActions';
import { SharingInviteBar } from '../calendar/SharingInviteBar';
import { ReadReceiptBar } from './ReadReceiptBar';
import { useReadingView } from './readingView';
import { formatFullDate, formatSize, senderName } from './messageList';

const useStyles = makeStyles({
  root: {
    flex: 1,
    minWidth: 0,
    minHeight: 0,
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    display: 'flex',
    flexDirection: 'column',
    overflow: 'hidden',
  },
  empty: { alignItems: 'center', justifyContent: 'center', gap: tokens.spacingVerticalS, color: tokens.colorNeutralForeground3 },
  emptyIcon: { color: tokens.colorBrandForeground1 },
  // analysis/95-webmail.md §2.5: the sender's 40px persona at x+27, the body column from x+79.
  nav: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalXS, padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalS} 0` },
  navSpacer: { flex: 1 },
  top: { padding: `${tokens.spacingVerticalL} ${tokens.spacingHorizontalL} ${tokens.spacingVerticalS} 27px` },
  subject: { minWidth: 0, margin: 0, overflowWrap: 'anywhere', fontSize: tokens.fontSizeBase500, lineHeight: tokens.lineHeightBase500, fontWeight: tokens.fontWeightSemibold },
  // 365's single message card: the persona, then the sender with the actions at the right, the recipients and the date.
  card: {
    margin: 0,
    padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalL} ${tokens.spacingVerticalM} 27px`,
    display: 'grid',
    gridTemplateColumns: '40px minmax(0, 1fr)',
    columnGap: tokens.spacingHorizontalM,
    alignItems: 'start',
  },
  cardMain: { minWidth: 0, display: 'flex', flexDirection: 'column', rowGap: '2px' },
  cardTop: { display: 'flex', alignItems: 'center', justifyContent: 'space-between', columnGap: tokens.spacingHorizontalS, minHeight: '32px' },
  cardBottom: { display: 'flex', alignItems: 'flex-start', justifyContent: 'space-between', columnGap: tokens.spacingHorizontalM },
  from: { display: 'flex', flexWrap: 'wrap', alignItems: 'baseline', columnGap: tokens.spacingHorizontalXS, minWidth: 0 },
  fromName: { fontWeight: tokens.fontWeightSemibold, fontSize: tokens.fontSizeBase300 },
  address: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  recipients: { color: tokens.colorNeutralForeground2, fontSize: tokens.fontSizeBase200, overflowWrap: 'anywhere' },
  date: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, whiteSpace: 'nowrap' },
  notice: { margin: `0 ${tokens.spacingHorizontalXL} ${tokens.spacingVerticalS} 79px` },
  attachments: { display: 'flex', flexWrap: 'wrap', gap: tokens.spacingHorizontalS, padding: `0 ${tokens.spacingHorizontalXL} ${tokens.spacingVerticalM} 79px` },
  chip: {
    display: 'grid',
    gridTemplateColumns: '20px minmax(0, 1fr)',
    columnGap: tokens.spacingHorizontalS,
    alignItems: 'center',
    width: '208px',
    boxSizing: 'border-box',
    padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalM}`,
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`,
    borderRadius: tokens.borderRadiusMedium,
    color: tokens.colorNeutralForeground1,
    textDecorationLine: 'none',
    ':hover': { backgroundColor: tokens.colorSubtleBackgroundHover },
  },
  chipIcon: { gridRow: 'span 2', color: tokens.colorBrandForeground1 },
  chipName: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200, fontWeight: tokens.fontWeightSemibold },
  chipSize: { fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3 },
  frame: { flex: 1, minHeight: 0, width: '100%', border: 'none', display: 'block', backgroundColor: 'transparent' },
  status: { flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center' },
});

function names(list: Recipient[]): string {
  return list.map((r) => r.emailAddress.name || r.emailAddress.address).join('; ');
}

export interface ReadingPaneProps {
  /** The selected message as the list has it (its read and flag state are the current ones). */
  summary?: MessageSummary;
  selectedId?: string;
  theme: ThemeName;
  onUpdate: (id: string, patch: MessagePatch) => void;
  onDelete: (id: string) => void;
  /** Reply / Reply all / Forward (the compose form opens with the server's draft). */
  onAnswer?: (id: string, kind: 'reply' | 'replyAll' | 'forward') => void;
  /** The single-pane layout (narrow): previous / next / close above the message. */
  nav?: { onPrev: () => void; onNext: () => void; onClose: () => void; hasPrev: boolean; hasNext: boolean };
  /** "More actions" (categorize, junk, print, ...). */
  actions?: MessageActions;
  /** The message is in Junk Email ("Not junk" instead of "Report junk"). */
  inJunk?: boolean;
}

export function ReadingPane({ summary, selectedId, theme, onAnswer, nav, actions, inJunk = false }: ReadingPaneProps) {
  const styles = useStyles();
  const api = useApi();
  const { list: master } = useMasterCategories();
  const [state, setState] = useState<{ id: string; message?: Message; error?: string } | null>(null);

  useEffect(() => {
    if (!selectedId) {
      setState(null);
      return;
    }
    let live = true;
    setState({ id: selectedId });
    api.message(selectedId).then(
      (message) => live && setState({ id: selectedId, message }),
      (e: unknown) => live && setState({ id: selectedId, error: e instanceof Error ? e.message : 'The message could not be opened.' }),
    );
    return () => {
      live = false;
    };
  }, [api, selectedId]);

  const message = state?.id === selectedId ? state?.message : undefined;
  const view = useReadingView();
  const doc = useMemo(() => {
    if (!message) return '';
    const html = bodyDocument(message.body, { dark: theme === 'dark' && !view.light, fontFamily: FONT_FAMILY });
    // Zoom of the body (View > Zoom).
    return view.zoom === 100 ? html : html.replace('</head>', `<style>body{zoom:${view.zoom / 100}}</style></head>`);
  }, [message, theme, view]);

  const navBar = nav && (
    <div className={styles.nav}>
      <Tooltip content="Open the previous item" relationship="label">
        <Button appearance="subtle" icon={<ArrowUp20Regular />} disabled={!nav.hasPrev} onClick={nav.onPrev} />
      </Tooltip>
      <Tooltip content="Open the next item" relationship="label">
        <Button appearance="subtle" icon={<ArrowDown20Regular />} disabled={!nav.hasNext} onClick={nav.onNext} />
      </Tooltip>
      <span className={styles.navSpacer} />
      <Tooltip content="Close" relationship="label">
        <Button appearance="subtle" icon={<Dismiss20Regular />} onClick={nav.onClose} />
      </Tooltip>
    </div>
  );

  if (!selectedId) {
    return (
      <main className={mergeClasses(styles.root, styles.empty)} aria-label="Reading Pane">
        <MailRead48Regular className={styles.emptyIcon} aria-hidden />
        <Text weight="semibold">Select an item to read</Text>
        <Text size={200}>Nothing is selected</Text>
      </main>
    );
  }
  // The header is the list's copy of the message until the message itself arrives (no spinner over the whole pane).
  const head: MessageSummary | Message | undefined = message ?? (summary?.id === selectedId ? summary : undefined);
  if (!head) {
    return (
      <main className={styles.root} aria-label="Reading Pane">
        {navBar}
        <div className={styles.status}>
          {state?.error ? (
            <MessageBar intent="error">
              <MessageBarBody>{state.error}</MessageBarBody>
            </MessageBar>
          ) : (
            <Spinner size="small" />
          )}
        </div>
      </main>
    );
  }
  const sender = senderName(head);
  const address = head.from?.emailAddress.address;
  const cc = message?.ccRecipients ?? [];
  return (
    <main className={styles.root} aria-label="Reading Pane">
      {navBar}
      <div className={styles.top}>
        <h2 className={styles.subject}>{head.subject || '(No subject)'}</h2>
      </div>
      <div className={styles.card}>
        <Avatar name={sender} size={40} color="colorful" aria-hidden />
        <div className={styles.cardMain}>
          <div className={styles.cardTop}>
            <div className={styles.from}>
              <span className={styles.fromName} data-testid="reading-sender">
                {sender}
              </span>
              {address && address !== sender && <span className={styles.address}>&lt;{address}&gt;</span>}
            </div>
            <Toolbar aria-label="Message actions" size="small">
              {onAnswer && (
                <>
                  <Tooltip content="Reply" relationship="label">
                    <ToolbarButton icon={<ArrowReply20Regular />} onClick={() => onAnswer(head.id, 'reply')} />
                  </Tooltip>
                  <Tooltip content="Reply all" relationship="label">
                    <ToolbarButton icon={<ArrowReplyAll20Regular />} onClick={() => onAnswer(head.id, 'replyAll')} />
                  </Tooltip>
                  <Tooltip content="Forward" relationship="label">
                    <ToolbarButton icon={<ArrowForward20Regular />} onClick={() => onAnswer(head.id, 'forward')} />
                  </Tooltip>
                </>
              )}
              {actions && <MoreActionsMenu summary={summary ?? head} message={message} inJunk={inJunk} theme={theme} actions={actions} />}
            </Toolbar>
          </div>
          <div className={styles.cardBottom}>
            <div>
              {head.toRecipients.length > 0 && <div className={styles.recipients}>To: {names(head.toRecipients)}</div>}
              {cc.length > 0 && <div className={styles.recipients}>Cc: {names(cc)}</div>}
            </div>
            <span className={styles.date}>{formatFullDate(new Date(head.receivedDateTime))}</span>
          </div>
        </div>
      </div>
      {((summary ?? head).categories ?? []).length > 0 && (
        <div className={styles.notice}>
          <CategoryPills names={(summary ?? head).categories} master={master} large wrap />
        </div>
      )}
      {message && <ReadReceiptBar message={message} />}
      {message && <SharingInviteBar message={message} />}
      {message?.hasBlockedImages && (
        <MessageBar className={styles.notice} intent="info">
          <MessageBarBody>To help protect your privacy, pictures from the web in this message were not downloaded.</MessageBarBody>
        </MessageBar>
      )}
      {message && message.attachments.length > 0 && (
        <div className={styles.attachments} aria-label="Attachments" role="list">
          {message.attachments.map((a) => (
            <a key={a.id} role="listitem" className={styles.chip} href={api.attachmentUrl(message.id, a.id)} download={a.name} title={a.name}>
              <Document20Regular className={styles.chipIcon} aria-hidden />
              <span className={styles.chipName}>{a.name}</span>
              <span className={styles.chipSize}>{formatSize(a.size)}</span>
            </a>
          ))}
        </div>
      )}
      {message ? (
        <iframe
          key={message.id}
          className={styles.frame}
          title="Message body"
          sandbox="allow-popups allow-popups-to-escape-sandbox"
          referrerPolicy="no-referrer"
          srcDoc={doc}
          data-testid="message-body"
        />
      ) : (
        <div className={styles.status}>{state?.error ? <MessageBar intent="error"><MessageBarBody>{state.error}</MessageBarBody></MessageBar> : <Spinner size="small" />}</div>
      )}
    </main>
  );
}
