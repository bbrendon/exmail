// The reading pane in conversation view: the conversation's topic, then its messages as stacked cards, newest first
// (Outlook's default "newest on top"). The chosen message (else the newest) and the unread ones are open; the others
// show the sender, the start of the text and the date, and open on a click. Each open card has its own actions (Reply,
// Reply all, Forward, More actions) and body; a message from another folder (Sent Items, ...) names it.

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
import { ArrowDown20Regular, ArrowForward20Regular, ArrowReply20Regular, ArrowReplyAll20Regular, ArrowUp20Regular, Checkmark16Filled, Dismiss20Regular, Document20Regular, Flag16Filled, Flag20Filled, Flag20Regular, Pin16Filled, Pin20Filled, Pin20Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { useApi } from '../api/context';
import type { Message, MessageSummary, Recipient } from '../api/types';
import { FONT_FAMILY, type ThemeName } from '../theme';
import { bodyDocument } from './body';
import { CategoryPills } from './categories/CategoryPills';
import { useMasterCategories } from './categories/store';
import { initialExpanded, topicOf } from './conversations';
import { SharingInviteBar } from '../calendar/SharingInviteBar';
import { ReadReceiptBar } from './ReadReceiptBar';
import { MoreActionsMenu, type MessageActions } from './MessageActions';
import { formatFullDate, formatListTime, formatSize, senderName } from './messageList';
import { useMailViewPrefs } from './viewPrefs';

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
  nav: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalXS, padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalS} 0` },
  navSpacer: { flex: 1 },
  subject: {
    margin: 0,
    padding: `${tokens.spacingVerticalL} ${tokens.spacingHorizontalL} ${tokens.spacingVerticalS} 27px`,
    overflowWrap: 'anywhere',
    fontSize: tokens.fontSizeBase500,
    lineHeight: tokens.lineHeightBase500,
    fontWeight: tokens.fontWeightSemibold,
  },
  scroll: { flex: 1, minHeight: 0, overflowY: 'auto', padding: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalL}` },
  card: {
    margin: `0 0 ${tokens.spacingVerticalS}`,
    borderRadius: tokens.borderRadiusLarge,
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    backgroundColor: tokens.colorNeutralBackground1,
    boxShadow: tokens.shadow2,
    overflow: 'hidden',
  },
  head: {
    display: 'grid',
    gridTemplateColumns: '40px minmax(0, 1fr) auto',
    columnGap: tokens.spacingHorizontalM,
    alignItems: 'start',
    padding: `${tokens.spacingVerticalM} ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 15px`,
    cursor: 'pointer',
    ':hover': { backgroundColor: tokens.colorSubtleBackgroundHover },
  },
  collapsedHead: { gridTemplateColumns: '32px minmax(0, 1fr) auto', alignItems: 'center', padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 19px` },
  from: { display: 'flex', flexWrap: 'wrap', alignItems: 'baseline', columnGap: tokens.spacingHorizontalXS, minWidth: 0 },
  fromName: { fontWeight: tokens.fontWeightSemibold, fontSize: tokens.fontSizeBase300 },
  unreadName: { fontWeight: tokens.fontWeightBold },
  address: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  folder: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  preview: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  recipients: { color: tokens.colorNeutralForeground2, fontSize: tokens.fontSizeBase200, overflowWrap: 'anywhere' },
  side: { display: 'flex', flexDirection: 'column', alignItems: 'flex-end', gap: '2px' },
  date: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, whiteSpace: 'nowrap' },
  flag: { color: tokens.colorPaletteRedForeground3 },
  marks: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalXS },
  pin: { color: tokens.colorNeutralForeground2 },
  done: { color: tokens.colorPaletteGreenForeground1 },
  pills: { padding: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 67px` },
  attachments: { display: 'flex', flexWrap: 'wrap', gap: tokens.spacingHorizontalS, padding: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalM} 67px` },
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
  },
  chipIcon: { gridRow: 'span 2', color: tokens.colorBrandForeground1 },
  chipName: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200, fontWeight: tokens.fontWeightSemibold },
  chipSize: { fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3 },
  receipt: { margin: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 67px` },
  notice: { margin: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 67px` },
  frame: { width: '100%', border: 'none', display: 'block', backgroundColor: 'transparent', minHeight: '60px' },
  toolbar: { padding: `0 ${tokens.spacingHorizontalM} ${tokens.spacingVerticalS} 59px` },
  status: { flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center' },
});

function names(list: Recipient[]): string {
  return list.map((r) => r.emailAddress.name || r.emailAddress.address).join('; ');
}

/** A body frame as tall as its content, so that the cards scroll as one page. Unlike the single reading pane's frame
 * it is same-origin, so that its height can be read; it still runs no script (no `allow-scripts`, and the document's
 * CSP has `script-src 'none'`), so the message can do nothing with that origin. */
function BodyFrame({ message, theme }: { message: Message; theme: ThemeName }) {
  const styles = useStyles();
  const ref = useRef<HTMLIFrameElement>(null);
  const doc = useMemo(() => bodyDocument(message.body, { dark: theme === 'dark', fontFamily: FONT_FAMILY, padding: '4px 24px 16px 67px' }), [message, theme]);
  useEffect(() => {
    const frame = ref.current;
    if (!frame) return;
    let ro: ResizeObserver | null = null;
    const fit = () => {
      // The body's own height: the document's is never less than the frame's.
      const body = frame.contentDocument?.body;
      if (body) frame.style.height = `${Math.min(20000, Math.ceil(Math.max(body.scrollHeight, body.getBoundingClientRect().height)))}px`;
    };
    const onLoad = () => {
      fit();
      const body = frame.contentDocument?.body;
      if (body && typeof ResizeObserver !== 'undefined') {
        ro = new ResizeObserver(fit);
        ro.observe(body);
      }
    };
    frame.addEventListener('load', onLoad);
    return () => {
      frame.removeEventListener('load', onLoad);
      ro?.disconnect();
    };
  }, [doc]);
  return (
    <iframe
      ref={ref}
      key={message.id}
      className={styles.frame}
      title="Message body"
      sandbox="allow-popups allow-popups-to-escape-sandbox allow-same-origin"
      referrerPolicy="no-referrer"
      srcDoc={doc}
      data-testid="message-body"
    />
  );
}

interface CardProps {
  summary: MessageSummary;
  open: boolean;
  onToggle: () => void;
  folderName?: string;
  inJunk: boolean;
  theme: ThemeName;
  actions: MessageActions;
  now: Date;
}

function Card({ summary, open, onToggle, folderName, inJunk, theme, actions, now }: CardProps) {
  const styles = useStyles();
  const api = useApi();
  const { list: master } = useMasterCategories();
  const [state, setState] = useState<{ message?: Message; error?: string }>({});
  useEffect(() => {
    if (!open || state.message) return;
    let live = true;
    api.message(summary.id).then(
      (message) => live && setState({ message }),
      (e: unknown) => live && setState({ error: e instanceof Error ? e.message : 'The message could not be opened.' }),
    );
    return () => {
      live = false;
    };
  }, [api, open, summary.id, state.message]);
  const message = state.message;
  const sender = senderName(summary);
  const address = summary.from?.emailAddress.address;
  const received = new Date(summary.receivedDateTime);
  const flagged = summary.flag.flagStatus === 'flagged';
  const complete = summary.flag.flagStatus === 'complete';
  const pinned = summary.isPinned === true;
  const toggleKey = (e: KeyboardEvent) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      onToggle();
    }
  };
  if (!open) {
    return (
      <article className={styles.card} data-testid="conversation-card" data-message-id={summary.id} data-expanded="false" aria-label={`${sender} ${summary.subject}`}>
        <div className={mergeClasses(styles.head, styles.collapsedHead)} role="button" tabIndex={0} aria-expanded={false} onClick={onToggle} onKeyDown={toggleKey}>
          <Avatar name={sender} size={32} color="colorful" aria-hidden />
          <div style={{ minWidth: 0 }}>
            <div className={styles.from}>
              <span className={mergeClasses(styles.fromName, !summary.isRead && styles.unreadName)}>{sender}</span>
              {folderName && <span className={styles.folder}>{folderName}</span>}
            </div>
            <div className={styles.preview}>{summary.bodyPreview}</div>
          </div>
          <div className={styles.side}>
            <span className={styles.date}>{formatListTime(received, now)}</span>
            <span className={styles.marks}>
              {pinned && <Pin16Filled className={styles.pin} aria-label="Pinned" />}
              {flagged && <Flag16Filled className={styles.flag} aria-label="Flagged" />}
              {complete && <Checkmark16Filled className={styles.done} aria-label="Complete" />}
            </span>
          </div>
        </div>
      </article>
    );
  }
  return (
    <article className={styles.card} data-testid="conversation-card" data-message-id={summary.id} data-expanded="true" aria-label={`${sender} ${summary.subject}`}>
      <div className={styles.head} role="button" tabIndex={0} aria-expanded onClick={onToggle} onKeyDown={toggleKey}>
        <Avatar name={sender} size={40} color="colorful" aria-hidden />
        <div style={{ minWidth: 0 }}>
          <div className={styles.from}>
            <span className={styles.fromName} data-testid="reading-sender">
              {sender}
            </span>
            {address && address !== sender && <span className={styles.address}>&lt;{address}&gt;</span>}
            {folderName && <span className={styles.folder}>{folderName}</span>}
          </div>
          {summary.toRecipients.length > 0 && <div className={styles.recipients}>To: {names(message?.toRecipients ?? summary.toRecipients)}</div>}
          {message && message.ccRecipients.length > 0 && <div className={styles.recipients}>Cc: {names(message.ccRecipients)}</div>}
        </div>
        <div className={styles.side}>
          <span className={styles.date}>{formatFullDate(received)}</span>
          <span className={styles.marks}>
            {pinned && <Pin16Filled className={styles.pin} aria-label="Pinned" />}
            {flagged && <Flag16Filled className={styles.flag} aria-label="Flagged" />}
            {complete && <Checkmark16Filled className={styles.done} aria-label="Complete" />}
            </span>
        </div>
      </div>
      <Toolbar aria-label="Message actions" size="small" className={styles.toolbar}>
        {!summary.isDraft && (
          <>
            <Tooltip content="Reply" relationship="label">
              <ToolbarButton icon={<ArrowReply20Regular />} onClick={() => actions.onAnswer(summary.id, 'reply')} />
            </Tooltip>
            <Tooltip content="Reply all" relationship="label">
              <ToolbarButton icon={<ArrowReplyAll20Regular />} onClick={() => actions.onAnswer(summary.id, 'replyAll')} />
            </Tooltip>
            <Tooltip content="Forward" relationship="label">
              <ToolbarButton icon={<ArrowForward20Regular />} onClick={() => actions.onAnswer(summary.id, 'forward')} />
            </Tooltip>
          </>
        )}
        <Tooltip content={flagged ? 'Unflag this message' : 'Flag this message'} relationship="label">
          <ToolbarButton
            className={flagged ? styles.flag : undefined}
            icon={flagged ? <Flag20Filled /> : <Flag20Regular />}
            aria-label={flagged ? 'Unflag this message' : 'Flag this message'}
            onClick={() => actions.onUpdate(summary.id, { flag: { flagStatus: flagged ? 'notFlagged' : 'flagged' } })}
          />
        </Tooltip>
        <Tooltip content={pinned ? 'Unpin this message' : 'Pin this message'} relationship="label">
          <ToolbarButton
            icon={pinned ? <Pin20Filled /> : <Pin20Regular />}
            aria-label={pinned ? 'Unpin this message' : 'Pin this message'}
            onClick={() => actions.onUpdate(summary.id, { isPinned: !pinned })}
          />
        </Tooltip>
        <MoreActionsMenu summary={summary} message={message} inJunk={inJunk} theme={theme} actions={actions} />
      </Toolbar>
      {(summary.categories ?? []).length > 0 && (
        <div className={styles.pills}>
          <CategoryPills names={summary.categories} master={master} large wrap />
        </div>
      )}
      {message && <ReadReceiptBar message={message} className={styles.receipt} />}
      {message && <SharingInviteBar message={message} className={styles.receipt} />}
      {state.error && (
        <MessageBar intent="error" className={styles.notice}>
          <MessageBarBody>{state.error}</MessageBarBody>
        </MessageBar>
      )}
      {!message && !state.error && <Spinner size="tiny" />}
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
      {message && <BodyFrame message={message} theme={theme} />}
    </article>
  );
}

export interface ConversationPaneProps {
  /** The conversation's messages newest first; undefined while they load. */
  thread?: MessageSummary[];
  error?: string;
  /** The message chosen in the list (open and scrolled to). */
  focusId?: string;
  /** Names of folders by id (a card from another folder names it). */
  folderNames: ReadonlyMap<string, string>;
  /** The folder the list shows. */
  folderId?: string;
  junkFolderId?: string;
  theme: ThemeName;
  actions: MessageActions;
  now: Date;
  nav?: { onPrev: () => void; onNext: () => void; onClose: () => void; hasPrev: boolean; hasNext: boolean };
}

export function ConversationPane({ thread, error, focusId, folderNames, folderId, junkFolderId, theme, actions, now, nav }: ConversationPaneProps) {
  const styles = useStyles();
  // Settings > Mail > Message list > Conversation order: the thread arrives newest first.
  const order = useMailViewPrefs().conversationSortOrder;
  const [open, setOpen] = useState<Set<string>>(() => new Set());
  const seededFor = useRef<string | undefined>(undefined);
  const scroll = useRef<HTMLDivElement>(null);
  // The cards open at first, per conversation and chosen message; later messages (a reply arriving) open when unread.
  useEffect(() => {
    if (!thread) return;
    const key = `${thread[thread.length - 1]?.conversationId}:${focusId}`;
    if (seededFor.current !== key) {
      seededFor.current = key;
      setOpen(initialExpanded(thread, focusId));
      return;
    }
    setOpen((o) => {
      const fresh = thread.filter((m) => !m.isRead && !o.has(m.id));
      return fresh.length ? new Set([...o, ...fresh.map((m) => m.id)]) : o;
    });
  }, [thread, focusId]);
  // Bring the chosen card into view.
  useEffect(() => {
    if (!thread || !focusId || focusId === thread[0]?.id) return;
    const el = scroll.current?.querySelector(`[data-message-id="${CSS.escape(focusId)}"]`);
    el?.scrollIntoView?.({ block: 'start' });
  }, [thread, focusId]);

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
  if (!thread) {
    return (
      <main className={styles.root} aria-label="Reading Pane">
        {navBar}
        <div className={styles.status}>
          {error ? (
            <MessageBar intent="error">
              <MessageBarBody>{error}</MessageBarBody>
            </MessageBar>
          ) : (
            <Spinner size="small" />
          )}
        </div>
      </main>
    );
  }
  const topic = topicOf(thread[0]?.subject ?? '') || '(No subject)';
  return (
    <main className={styles.root} aria-label="Reading Pane" data-testid="conversation-pane">
      {navBar}
      <h2 className={styles.subject}>{topic}</h2>
      <div className={styles.scroll} ref={scroll}>
        {thread.length === 0 && <Text>This conversation has no messages here.</Text>}
        {(order === 'newestOnBottom' ? [...thread].reverse() : thread).map((m) => (
          <Card
            key={m.id}
            summary={m}
            open={open.has(m.id)}
            onToggle={() =>
              setOpen((o) => {
                const n = new Set(o);
                if (!n.delete(m.id)) n.add(m.id);
                return n;
              })
            }
            folderName={m.parentFolderId !== folderId ? folderNames.get(m.parentFolderId) : undefined}
            inJunk={m.parentFolderId === junkFolderId}
            theme={theme}
            actions={actions}
            now={now}
          />
        ))}
      </div>
    </main>
  );
}
