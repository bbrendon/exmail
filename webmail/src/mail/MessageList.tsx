// The virtualized message list: date group headers, Outlook's three-line items (unread bold with the blue bar),
// hover actions and the keyboard (Up/Down, Delete, Ctrl+Q read, Ctrl+U unread, Ctrl+A select all, Esc clear,
// Ctrl+Space tick). Multi-select (§2.4): the avatar turns into a round check on hover and while any message is
// ticked; Ctrl+click and Shift+click (selection.ts). Rows can be dragged onto folders, open a context menu, show
// attachment chips (a 108px row) and highlight the words of a search.

import { SwipeReveal, useSwipe } from './swipe';
import { useRowFormat } from './automation/useRowFormat';
import { useLocalPrefs, type SwipeAction } from '../settings/local';
import { Avatar, Button, Spinner, Text, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import {
  Attach16Regular,
  CheckmarkCircle20Filled,
  ChevronDown16Regular,
  Circle20Regular,
  Document16Regular,
  DocumentPdf16Regular,
  Image16Regular,
  ChevronRight12Regular,
  ChevronRight16Regular,
  ChevronDown12Regular,
  Delete20Regular,
  Checkmark16Regular,
  Flag16Filled,
  Pin16Filled,
  Pin20Filled,
  Pin20Regular,
  Flag20Filled,
  Flag20Regular,
  Important16Filled,
  MailRead20Regular,
  MailUnread20Regular,
} from '@fluentui/react-icons';
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type DragEvent, type KeyboardEvent, type MouseEvent, type ReactNode } from 'react';
import type { AttachmentPreview, MasterCategory, MessagePatch, MessageSummary } from '../api/types';
import { owa } from '../theme';
import { CategoryPills } from './categories/CategoryPills';
import { canExpand, rowMessageIds, type ListMessage } from './conversations';
import { splitHighlight } from './search/kql';
import {
  CHILD_HEIGHT,
  HEADER_HEIGHT,
  rowMetrics,
  messageRowHeight,
  type Grouping,
  type RowMetrics,
  buildRows,
  formatListTime,
  stepStop,
  type ListStop,
  rowOffsets,
  scrollToShow,
  senderName,
  shownMessages,
  visibleRange,
} from './messageList';

// analysis/95-webmail.md §2.4: 72px rows (539 wide; the rest of the 557px list is kept for the scrollbar); avatar 32px
// at [32,10], text from x 72 to 24px before the right edge; sender 14/20 (700 unread), subject and time 12/16 (700 and
// OWA's --themePrimary unread), preview 12/16 foreground3; a 4px brand bar on unread rows; three 24px hover actions
// ending 24px before the right edge. Hover #0C3B5E / #EBF3FC, selected #0A2E4A / #CFE4FA. Date-group headers: a 29px
// block, 12/600 foreground1 label at x 72, collapsible.
const useStyles = makeStyles({
  viewport: { flex: 1, minHeight: 0, overflowY: 'auto', position: 'relative', outlineStyle: 'none', scrollbarGutter: 'stable' },
  canvas: { position: 'relative', width: '100%' },
  // 365 (owa.AppBoot MailListGroupHeader, live capture 2026-12-19): a div[role=button], 29px, 1px bottom border; a 12px
  // chevron at x 40, y 8; the label (12/600) at x 72, y 6; no item count; the 24px "Header action menu" button at the
  // right (width-48, y 2) shows on hover, focus and while its menu is open.
  header: {
    position: 'absolute',
    left: 0,
    right: 0,
    height: `${HEADER_HEIGHT}px`,
    boxSizing: 'border-box',
    borderBottom: `1px solid ${tokens.colorNeutralStroke2}`,
    backgroundColor: 'transparent',
    color: tokens.colorNeutralForeground1,
    fontFamily: 'inherit',
    fontSize: tokens.fontSizeBase200,
    lineHeight: tokens.lineHeightBase200,
    fontWeight: tokens.fontWeightSemibold,
    cursor: 'pointer',
    ':hover': { backgroundColor: owa('rowHover') },
    // 365 .HJne5: `outline-offset: -1px` (the focus ring of a header reached with the keyboard stays inside it).
    ':focus-visible': { outlineOffset: '-1px', outlineWidth: '1px', outlineStyle: 'solid', outlineColor: tokens.colorStrokeFocus2 },
    // Hidden until the header is hovered or focused, or its menu is open (365 shows it on one header at a time).
    '& .wm-hdr-btn': { visibility: 'hidden' },
    ':hover .wm-hdr-btn': { visibility: 'visible' },
    ':focus-within .wm-hdr-btn': { visibility: 'visible' },
    '& .wm-hdr-btn[aria-expanded=true]': { visibility: 'visible' },
  },
  chevron: { position: 'absolute', left: '40px', top: '8px', width: '12px', height: '12px', flexShrink: 0 },
  headerLabel: { position: 'absolute', left: '72px', top: '6px', height: '16px', right: '56px', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' },
  headerMenuAt: { position: 'absolute', right: '24px', top: '2px', width: '24px', height: '24px' },
  row: {
    position: 'absolute',
    left: 0,
    right: 0,
    // The avatar gives way to the round check on hover (and in check mode).
    ':hover .wm-avatar': { visibility: 'hidden' },
    ':hover .wm-check': { display: 'flex' },
    boxSizing: 'border-box',
    display: 'grid',
    gridTemplateColumns: '32px minmax(0, 1fr)',
    columnGap: tokens.spacingHorizontalS,
    alignItems: 'start',
    padding: '9px 24px 0 32px',
    cursor: 'pointer',
    backgroundColor: 'transparent',
    color: tokens.colorNeutralForeground1,
    ':hover': { backgroundColor: owa('rowHover') },
  },
  unread: {
    '::before': {
      content: '""',
      position: 'absolute',
      left: 0,
      top: 0,
      bottom: 0,
      width: '4px',
      backgroundColor: tokens.colorCompoundBrandStroke,
    },
  },
  selected: { backgroundColor: owa('rowSelected'), ':hover': { backgroundColor: owa('rowSelected') } },
  // The right-clicked row (§2.6).
  menuOpen: { backgroundColor: owa('rowSelectedUnfocused') },
  lead: { position: 'relative', width: '32px', height: '32px', marginTop: '1px' },
  avatar: {},
  check: {
    position: 'absolute',
    inset: 0,
    display: 'none',
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: '50%',
    color: owa('checkIdle'),
    cursor: 'pointer',
    '& svg': { width: '20px', height: '20px' },
  },
  checkOn: { display: 'flex', color: tokens.colorCompoundBrandForeground1 },
  checkMode: { '& .wm-avatar': { visibility: 'hidden' }, '& .wm-check': { display: 'flex' } },
  mark: { backgroundColor: '#FFF100', color: '#000000', borderRadius: '2px' },
  chips: { display: 'flex', columnGap: '8px', marginTop: '8px', height: '28px', minWidth: 0, overflow: 'hidden' },
  chip: {
    display: 'inline-flex',
    alignItems: 'center',
    columnGap: '4px',
    maxWidth: '180px',
    minWidth: 0,
    height: '28px',
    boxSizing: 'border-box',
    padding: '0 8px',
    borderRadius: tokens.borderRadiusMedium,
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    fontSize: tokens.fontSizeBase200,
    color: tokens.colorNeutralForeground2,
    flexShrink: 0,
  },
  chipName: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  chipMore: { fontSize: tokens.fontSizeBase200, color: tokens.colorNeutralForeground3, alignSelf: 'center' },
  lines: { minWidth: 0, display: 'flex', flexDirection: 'column' },
  line1: { display: 'flex', alignItems: 'center', columnGap: tokens.spacingHorizontalXS, minWidth: 0, height: '19px', lineHeight: '20px' },
  line: { display: 'flex', alignItems: 'center', columnGap: tokens.spacingHorizontalS, minWidth: 0, height: '16px', lineHeight: '16px' },
  sender: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase300 },
  subject: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200 },
  bold: { fontWeight: tokens.fontWeightBold },
  unreadText: { color: owa('themePrimary'), fontWeight: tokens.fontWeightBold },
  time: { flexShrink: 0, fontSize: tokens.fontSizeBase200 },
  preview: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200, lineHeight: '16px', color: tokens.colorNeutralForeground3 },
  icons: { display: 'flex', alignItems: 'center', columnGap: '4px', color: tokens.colorNeutralForeground3, flexShrink: 0 },
  flagIcon: { color: tokens.colorPaletteRedForeground3 },
  pinIcon: { color: tokens.colorBrandForeground1 },
  completeIcon: { color: tokens.colorPaletteGreenForeground1 },
  actionPinned: { color: tokens.colorBrandForeground1 },
  important: { color: tokens.colorPaletteRedForeground3 },
  actions: { position: 'absolute', top: '6px', right: '24px', display: 'flex' },
  action: { minWidth: '24px', width: '24px', height: '24px', padding: 0, color: tokens.colorNeutralForeground3 },
  actionFlagged: { color: tokens.colorPaletteRedForeground3 },
  status: { flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: tokens.spacingVerticalXS, color: tokens.colorNeutralForeground3, textAlign: 'center', padding: tokens.spacingHorizontalL },
  more: { display: 'flex', justifyContent: 'center', padding: tokens.spacingVerticalS },
  // Conversation rows: the expand chevron in the left gutter, the count after the senders.
  expand: {
    position: 'absolute',
    left: '6px',
    top: '24px',
    minWidth: '20px',
    width: '20px',
    height: '20px',
    padding: 0,
    color: tokens.colorNeutralForeground3,
  },
  count: { flexShrink: 0, fontSize: tokens.fontSizeBase200, color: tokens.colorNeutralForeground3 },
  child: {
    position: 'absolute',
    left: 0,
    right: 0,
    boxSizing: 'border-box',
    display: 'grid',
    gridTemplateColumns: 'minmax(0, 1fr) auto',
    columnGap: tokens.spacingHorizontalS,
    alignContent: 'center',
    padding: '0 24px 0 72px',
    cursor: 'pointer',
    color: tokens.colorNeutralForeground1,
    ':hover': { backgroundColor: owa('rowHover') },
  },
  childLine: { minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: tokens.fontSizeBase200, lineHeight: '16px' },
  childFolder: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, lineHeight: '16px' },
  childSide: { display: 'flex', flexDirection: 'column', alignItems: 'flex-end' },
});

const ROOMY_METRICS = rowMetrics('roomy');

/** The drag data type of messages dragged onto a folder (a JSON array of message ids). */
export const DRAG_TYPE = 'application/x-exmail-messages';

export interface Mods {
  ctrl: boolean;
  shift: boolean;
}

/** Where a group header's menu opens when it was asked for with the pointer (right-click) or the keyboard. */
export interface HeaderMenuAt {
  x: number;
  y: number;
}

export interface MessageListProps {
  messages: ListMessage[];
  selectedId?: string;
  /** Ticked messages (multi-select). */
  checked?: ReadonlySet<string>;
  loading: boolean;
  /** More messages exist on the server. */
  hasMore: boolean;
  onLoadMore: () => void;
  /** Keyboard moves and plain selection. */
  onSelect: (id: string) => void;
  /** A click on a row, with Ctrl / Shift (default: `onSelect`). */
  onClickRow?: (id: string, mods: Mods) => void;
  /** A click on a row's round check (or Ctrl+Space). */
  onToggleCheck?: (id: string) => void;
  /** Ctrl+A. */
  onSelectAll?: () => void;
  /** Esc with messages ticked. */
  onClearChecks?: () => void;
  /** Right click at the pointer. */
  onContextMenu?: (id: string, x: number, y: number) => void;
  /** The ids a drag of this row carries (default: the row). */
  dragIds?: (id: string) => string[];
  onUpdate: (id: string, patch: MessagePatch) => void;
  onDelete: (id: string) => void;
  /** The Archive swipe action. */
  onArchive?: (id: string) => void;
  /** The "Header action menu" button of a group header (the menu acts on every message of the group). */
  headerMenu?: (label: string, at: HeaderMenuAt | undefined, onAtClose: () => void) => ReactNode;
  /** What the group headers are (default: the date). Keep the object between renders. */
  grouping?: Grouping;
  /** Today, for the date groups (re-rendered by the parent from time to time). */
  now: Date;
  /** The empty state's heading (default "Nothing in folder"). */
  emptyText?: string;
  /** The empty state's second line. */
  emptyDetail?: string;
  /** Words to highlight (search results). */
  highlight?: readonly string[];
  /** Row heights (Settings > Layout > Message height). */
  metrics?: RowMetrics;
  /** Conversations shown expanded, with their messages (newest first). */
  expanded?: ReadonlyMap<string, MessageSummary[]>;
  /** The chevron of a conversation row. */
  onToggleExpand?: (m: ListMessage) => void;
  /** A message of an expanded conversation clicked. */
  onSelectChild?: (row: ListMessage, child: MessageSummary) => void;
  /** The master categories (pill colours). */
  categories?: readonly MasterCategory[];
  /** Folder names by id (children from other folders). */
  folderNames?: ReadonlyMap<string, string>;
}

interface RowProps {
  message: ListMessage;
  metrics: RowMetrics;
  expanded: boolean;
  onToggleExpand?: (m: ListMessage) => void;
  categories: readonly MasterCategory[];
  top: number;
  selected: boolean;
  checked: boolean;
  checkMode: boolean;
  menuOpen: boolean;
  now: Date;
  highlight?: readonly string[];
  onClickRow: (id: string, mods: Mods) => void;
  onToggleCheck: (id: string) => void;
  onContextMenu?: (id: string, x: number, y: number) => void;
  dragIds?: (id: string) => string[];
  onUpdate: (id: string, patch: MessagePatch) => void;
  onDelete: (id: string) => void;
  /** Settings > Mail > Customize actions > Swipe. */
  swipeRight: SwipeAction;
  swipeLeft: SwipeAction;
  onArchive?: (id: string) => void;
}

const stop = (e: MouseEvent) => e.stopPropagation();

function Marked({ text, terms }: { text: string; terms?: readonly string[] }) {
  const styles = useStyles();
  if (!terms || terms.length === 0) return <>{text}</>;
  return (
    <>
      {splitHighlight(text, terms).map((p, i) =>
        p.hit ? (
          <mark key={i} className={styles.mark}>
            {p.text}
          </mark>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

function chipIcon(p: AttachmentPreview) {
  if (p.contentType === 'application/pdf') return <DocumentPdf16Regular />;
  if (p.contentType.startsWith('image/')) return <Image16Regular />;
  return <Document16Regular />;
}

/** Chips shown per row; the rest as "+n". */
const MAX_CHIPS = 3;

const NO_CATEGORIES: readonly MasterCategory[] = [];

const MessageRow = memo(function MessageRow({ message: m, metrics, expanded, onToggleExpand, categories, top, selected, checked, checkMode, menuOpen, now, highlight, onClickRow, onToggleCheck, onContextMenu, dragIds, onUpdate, onDelete, swipeRight, swipeLeft, onArchive }: RowProps) {
  const styles = useStyles();
  const conv = m.conversation;
  // A conversation names its senders (newest first), as Outlook's conversation rows do.
  const sender = conv && conv.uniqueSenders.length > 1 ? conv.uniqueSenders.join('; ') : senderName(m);
  const count = conv ? Math.max(conv.globalMessageCount, conv.messageCount) : 1;
  const expandable = canExpand(m);
  const received = new Date(m.receivedDateTime);
  const flagged = m.flag.flagStatus === 'flagged';
  const complete = m.flag.flagStatus === 'complete';
  const pinned = m.isPinned === true;
  const unread = !m.isRead;
  const chips = m.attachmentPreviews ?? [];
  const fmt = useRowFormat(m);
  const previewOn = useLocalPrefs().messagePreview;
  // The swipe actions run the same commands as the row's hover actions (365: `Ln(action)` = the table's triage command).
  const swipe = useSwipe(
    (dx) => (dx > 0 ? swipeRight : swipeLeft),
    (action) => {
      if (action === 'delete') onDelete(m.id);
      else if (action === 'archive') onArchive?.(m.id);
      else if (action === 'read') onUpdate(m.id, { isRead: unread });
      else if (action === 'flag') onUpdate(m.id, { flag: { flagStatus: flagged ? 'notFlagged' : 'flagged' } });
      else if (action === 'pin') onUpdate(m.id, { isPinned: !pinned });
    },
  );
  const sw = swipe.state;
  const rowHeight = messageRowHeight(m, metrics);
  return (
    <>
      {sw && sw.dx !== 0 && <SwipeReveal right={sw.dx > 0} action={sw.dx > 0 ? swipeRight : swipeLeft} passed={sw.commit || Math.abs(sw.dx) > 56} unread={unread} top={top} height={rowHeight} big={metrics.height >= 72} />}
    <div
      id={`msg-${m.id}`}
      role="option"
      aria-selected={selected || checked}
      data-message-id={m.id}
      data-unread={unread || undefined}
      data-checked={checked || undefined}
      data-conversation={conv ? conv.id : undefined}
      data-count={conv ? count : undefined}
      className={mergeClasses('wm-row', styles.row, (selected || checked) && styles.selected, menuOpen && styles.menuOpen, unread && styles.unread, checkMode && styles.checkMode)}
      style={{
        top: top / metrics.zoom,
        height: rowHeight / metrics.zoom,
        paddingTop: metrics.padTop / metrics.zoom,
        zoom: metrics.zoom === 1 ? undefined : metrics.zoom,
        // Horizontal drags are the swipe; the browser keeps the vertical scroll.
        touchAction: 'pan-y',
        ...fmt,
        ...(sw && sw.dx !== 0 ? { transform: `translate3d(${sw.dx / metrics.zoom}px, 0, 0)`, transition: sw.commit ? 'transform 200ms' : 'none', willChange: 'transform', zIndex: 1, backgroundColor: tokens.colorNeutralBackground1 } : null),
      }}
      {...swipe.handlers}
      data-wm-fmt={fmt ? '' : undefined}
      draggable
      onDragStart={(e: DragEvent<HTMLDivElement>) => {
        const ids = dragIds ? dragIds(m.id) : [m.id];
        e.dataTransfer.setData(DRAG_TYPE, JSON.stringify(ids));
        e.dataTransfer.setData('text/plain', ids.length === 1 ? m.subject || '(No subject)' : `${ids.length} items`);
        e.dataTransfer.effectAllowed = 'move';
      }}
      onMouseDown={(e) => {
        // Shift+click selects a range, not text.
        if (e.shiftKey) e.preventDefault();
      }}
      onClick={(e) => !swipe.consumeClick() && onClickRow(m.id, { ctrl: e.ctrlKey || e.metaKey, shift: e.shiftKey })}
      onContextMenu={
        onContextMenu
          ? (e) => {
              e.preventDefault();
              onContextMenu(m.id, e.clientX, e.clientY);
            }
          : undefined
      }
    >
      {expandable && (
        <Button
          size="small"
          appearance="transparent"
          className={styles.expand}
          style={{ top: Math.max(4, (metrics.height / metrics.zoom - 20) / 2) }}
          tabIndex={-1}
          aria-label={expanded ? 'Collapse conversation' : 'Expand conversation'}
          aria-expanded={expanded}
          icon={expanded ? <ChevronDown16Regular /> : <ChevronRight16Regular />}
          onMouseDown={(e) => e.preventDefault()}
          onClick={(e) => {
            e.stopPropagation();
            onToggleExpand?.(m);
          }}
        />
      )}
      <div className={styles.lead}>
        <Avatar className={mergeClasses('wm-avatar', styles.avatar)} name={sender} size={32} color="colorful" aria-hidden />
        <span
          className={mergeClasses('wm-check', styles.check, checked && styles.checkOn)}
          role="checkbox"
          aria-checked={checked}
          aria-label="Select a message"
          data-testid="row-check"
          onMouseDown={(e) => e.preventDefault()}
          onClick={(e) => {
            e.stopPropagation();
            onToggleCheck(m.id);
          }}
        >
          {checked ? <CheckmarkCircle20Filled /> : <Circle20Regular />}
        </span>
      </div>
      <div className={styles.lines}>
        <div className={styles.line1}>
          <span className={mergeClasses(styles.sender, unread && styles.bold)}>
            <Marked text={sender} terms={highlight} />
          </span>
          {count > 1 && (
            <span className={styles.count} aria-label={`${count} messages`}>
              {count}
            </span>
          )}
          <span className={mergeClasses('wm-icons', styles.icons)}>
            {m.importance === 'high' && <Important16Filled className={styles.important} aria-label="High importance" />}
            {m.hasAttachments && <Attach16Regular aria-label="Has attachments" />}
            {pinned && <Pin16Filled className={styles.pinIcon} aria-label="Pinned" />}
            {flagged && <Flag16Filled className={styles.flagIcon} aria-label="Flagged" />}
            {complete && <Checkmark16Regular className={styles.completeIcon} aria-label="Complete" />}
          </span>
        </div>
        <div className={styles.line}>
          <span className={mergeClasses(styles.subject, unread && styles.unreadText)}>
            <Marked text={m.subject || '(No subject)'} terms={highlight} />
          </span>
          <CategoryPills names={m.categories} master={categories} />
          <span className={mergeClasses(styles.time, unread && styles.unreadText)} title={received.toLocaleString()}>
            {formatListTime(received, now)}
          </span>
        </div>
        {metrics.showPreview && previewOn && (
          <div className={styles.preview}>
            <Marked text={m.bodyPreview} terms={highlight} />
          </div>
        )}
        {metrics.showChips && chips.length > 0 && (
          <div className={styles.chips} data-testid="attachment-chips">
            {chips.slice(0, MAX_CHIPS).map((p, i) => (
              <span key={i} className={styles.chip} title={p.name}>
                {chipIcon(p)}
                <span className={styles.chipName}>{p.name}</span>
              </span>
            ))}
            {chips.length > MAX_CHIPS && <span className={styles.chipMore}>+{chips.length - MAX_CHIPS}</span>}
          </div>
        )}
      </div>
      {/* Clicks here must not take the focus from the list (its keyboard keeps working). */}
      <div className={mergeClasses('wm-actions', styles.actions)} onClick={stop} onMouseDown={(e) => e.preventDefault()}>
        <Tooltip content="Delete" relationship="label">
          <Button size="small" appearance="transparent" className={styles.action} tabIndex={-1} icon={<Delete20Regular />} onClick={() => onDelete(m.id)} />
        </Tooltip>
        <Tooltip content={unread ? 'Mark as read' : 'Mark as unread'} relationship="label">
          <Button
            size="small"
            appearance="transparent"
            className={styles.action}
            tabIndex={-1}
            icon={unread ? <MailRead20Regular /> : <MailUnread20Regular />}
            onClick={() => onUpdate(m.id, { isRead: unread })}
          />
        </Tooltip>
        <Tooltip content={pinned ? 'Unpin this message' : 'Pin this message'} relationship="label">
          <Button
            size="small"
            appearance="transparent"
            tabIndex={-1}
            aria-label={pinned ? 'Unpin' : 'Pin'}
            className={mergeClasses(styles.action, pinned && styles.actionPinned)}
            icon={pinned ? <Pin20Filled /> : <Pin20Regular />}
            onClick={() => onUpdate(m.id, { isPinned: !pinned })}
          />
        </Tooltip>
        <Tooltip content={flagged ? 'Unflag this message' : 'Flag this message'} relationship="label">
          <Button
            size="small"
            appearance="transparent"
            tabIndex={-1}
            className={mergeClasses(styles.action, flagged && styles.actionFlagged)}
            icon={flagged ? <Flag20Filled /> : <Flag20Regular />}
            onClick={() => onUpdate(m.id, { flag: { flagStatus: flagged ? 'notFlagged' : 'flagged' } })}
          />
        </Tooltip>
      </div>
    </div>
    </>
  );
});

/** A message of an expanded conversation: sender, folder (when not this one), time and the start of the text. */
function ChildRow({ row, message: c, top, selected, folderName, now, onClick }: { row: ListMessage; message: MessageSummary; top: number; selected: boolean; folderName?: string; now: Date; onClick: (row: ListMessage, c: MessageSummary) => void }) {
  const styles = useStyles();
  const unread = !c.isRead;
  return (
    <div
      role="option"
      aria-selected={selected}
      data-child-id={c.id}
      data-testid="conversation-child"
      className={mergeClasses(styles.child, selected && styles.selected, unread && styles.unread)}
      style={{ top, height: CHILD_HEIGHT }}
      onClick={() => onClick(row, c)}
    >
      <div style={{ minWidth: 0 }}>
        <div className={mergeClasses(styles.childLine, unread && styles.bold)}>{senderName(c)}</div>
        <div className={mergeClasses(styles.childLine, styles.preview)}>{c.bodyPreview || c.subject}</div>
      </div>
      <div className={styles.childSide}>
        <span className={mergeClasses(styles.time, unread && styles.unreadText)}>{formatListTime(new Date(c.receivedDateTime), now)}</span>
        {folderName && <span className={styles.childFolder}>{folderName}</span>}
      </div>
    </div>
  );
}

const NO_CHECKS: ReadonlySet<string> = new Set();
const NO_EXPANDED: ReadonlyMap<string, MessageSummary[]> = new Map();
const NO_NAMES: ReadonlyMap<string, string> = new Map();

export function MessageList({
  messages,
  selectedId,
  checked = NO_CHECKS,
  loading,
  hasMore,
  onLoadMore,
  onSelect,
  onClickRow,
  onToggleCheck,
  onSelectAll,
  onClearChecks,
  onContextMenu,
  dragIds,
  onUpdate,
  onDelete,
  onArchive,
  now,
  grouping,
  headerMenu,
  emptyText,
  emptyDetail,
  highlight,
  menuFor,
  metrics = ROOMY_METRICS,
  expanded = NO_EXPANDED,
  onToggleExpand,
  onSelectChild,
  categories = NO_CATEGORIES,
  folderNames = NO_NAMES,
}: MessageListProps & { menuFor?: string }) {
  const styles = useStyles();
  const clickRow = useCallback((id: string, mods: Mods) => (onClickRow ? onClickRow(id, mods) : onSelect(id)), [onClickRow, onSelect]);
  const toggleCheck = useCallback((id: string) => (onToggleCheck ? onToggleCheck(id) : onSelect(id)), [onToggleCheck, onSelect]);
  const checkMode = checked.size > 0;
  const { swipeRight, swipeLeft } = useLocalPrefs();
  const viewport = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState({ top: 0, height: 800 });
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => new Set());
  // Another order has other groups.
  useEffect(() => setCollapsed(new Set()), [grouping]);
  const toggleGroup = (label: string) =>
    setCollapsed((c) => {
      const n = new Set(c);
      if (!n.delete(label)) n.add(label);
      return n;
    });
  const rows = useMemo(() => buildRows(messages, now, undefined, collapsed, expanded, grouping), [messages, now, collapsed, expanded, grouping]);
  // The group header the keyboard is on (365: tableView.headerToFocus), and the header menu opened at a point.
  const [focusHdr, setFocusHdr] = useState<string | null>(null);
  // Where the arrow keys last put the keyboard. Selecting goes through the route and focusing a header through state, both
  // of which land a render later, so two quick presses must not read the position the first one left (they would
  // step from the old row). Valid while the list still shows the selection it was set against, or the one it chose.
  const kbPos = useRef<{ stop: ListStop; was: string | undefined } | null>(null);
  const [hdrMenu, setHdrMenu] = useState<{ label: string; at: HeaderMenuAt } | null>(null);
  // The keyboard moves through what is shown (not through collapsed groups).
  const shown = useMemo(() => shownMessages(rows), [rows]);
  const offsets = useMemo(() => rowOffsets(rows, metrics), [rows, metrics]);
  const total = offsets[rows.length] ?? 0;
  const [start, end] = visibleRange(offsets, scroll.top, scroll.height);

  // Keyboard to a header: scroll it into view, then give it focus once it is drawn.
  // A layout effect: the header can be remounted by the render that toggles its group (the window of drawn rows moves),
  // and the key pressed next must not find the focus on the page body.
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el || focusHdr === null) return;
    const i = rows.findIndex((r) => r.kind === 'header' && r.label === focusHdr);
    if (i < 0) return;
    const to = scrollToShow(offsets, i, el.scrollTop, el.clientHeight);
    if (to !== null) el.scrollTop = to;
    const h = [...el.querySelectorAll<HTMLElement>('[data-group-header]')].find((x) => x.dataset.groupHeader === focusHdr);
    if (h && document.activeElement !== h) h.focus({ preventScroll: true });
  }, [focusHdr, rows, offsets, start, end]);

  const measure = useCallback(() => {
    const el = viewport.current;
    if (el) setScroll({ top: el.scrollTop, height: el.clientHeight });
  }, []);

  useLayoutEffect(() => {
    measure();
    const el = viewport.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [measure]);

  // Near the end: the next page.
  useEffect(() => {
    if (hasMore && !loading && scroll.top + scroll.height >= total - 4 * metrics.height) onLoadMore();
  }, [hasMore, loading, scroll, total, onLoadMore, metrics]);

  // Keep the selected message in view (keyboard moves, a delete that selects the next one).
  useEffect(() => {
    const el = viewport.current;
    if (!el || !selectedId) return;
    const i = rows.findIndex((r) => (r.kind === 'child' ? r.message.id === selectedId : r.kind === 'message' && rowMessageIds(r.message).includes(selectedId)));
    if (i < 0) return;
    const to = scrollToShow(offsets, i, el.scrollTop, el.clientHeight);
    if (to !== null) el.scrollTop = to;
  }, [selectedId, rows, offsets]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const ctrl = e.ctrlKey || e.metaKey;
    const current = shown.find((m) => m.id === selectedId) ?? shown.find((m) => rowMessageIds(m).includes(selectedId ?? ''));
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      // 365 (the mail list selection navigator): the group headers are stops of the arrow keys.
      const kb = kbPos.current;
      const kbValid = kb && (selectedId === kb.was || ('message' in kb.stop && selectedId === kb.stop.message));
      const from: ListStop | undefined = kbValid ? kb.stop : focusHdr !== null ? { header: focusHdr } : current || selectedId ? { message: current?.id ?? selectedId! } : undefined;
      const next = stepStop(rows, from, e.key === 'ArrowDown' ? 1 : -1);
      if (next) kbPos.current = { stop: next, was: selectedId };
      if (next && 'header' in next) setFocusHdr(next.header);
      else if (next) {
        setFocusHdr(null);
        viewport.current?.focus({ preventScroll: true });
        onSelect(next.message);
      }
    } else if (focusHdr !== null) {
      // The other list shortcuts act on a message, not on a header.
    } else if (e.key === 'Home' || e.key === 'End') {
      e.preventDefault();
      const m = e.key === 'Home' ? shown[0] : shown[shown.length - 1];
      if (m) onSelect(m.id);
    } else if (e.key === 'Delete' && !ctrl && !e.shiftKey && current) {
      e.preventDefault();
      onDelete(current.id);
    } else if (ctrl && (e.key === 'q' || e.key === 'Q') && current) {
      e.preventDefault();
      onUpdate(current.id, { isRead: true });
    } else if (ctrl && (e.key === 'u' || e.key === 'U') && current) {
      e.preventDefault();
      onUpdate(current.id, { isRead: false });
    } else if (ctrl && (e.key === 'a' || e.key === 'A') && onSelectAll) {
      e.preventDefault();
      onSelectAll();
    } else if (e.key === 'Escape' && checked.size > 0 && onClearChecks) {
      e.preventDefault();
      onClearChecks();
    } else if (ctrl && e.key === ' ' && current) {
      e.preventDefault();
      toggleCheck(current.id);
    } else if (e.key === 'Insert' && !e.shiftKey && current) {
      e.preventDefault();
      onUpdate(current.id, { flag: { flagStatus: current.flag.flagStatus === 'flagged' ? 'notFlagged' : 'flagged' } });
    }
  };

  if (messages.length === 0) {
    return (
      <div className={styles.status}>
        {loading ? (
          <Spinner size="small" label="Loading..." />
        ) : (
          <>
            <Text weight="semibold">{emptyText ?? 'Nothing in folder'}</Text>
            <Text size={200}>{emptyDetail ?? 'Looks empty over here.'}</Text>
          </>
        )}
      </div>
    );
  }

  const drawn = [];
  for (let i = start; i < end; i++) {
    const r = rows[i];
    if (r.kind === 'header') {
      drawn.push(
        <div
          key={r.key}
          role="button"
          tabIndex={-1}
          aria-label={r.label}
          title={r.label}
          data-group-header={r.label}
          className={styles.header}
          style={{ top: offsets[i] }}
          aria-expanded={!r.collapsed}
          onClick={() => toggleGroup(r.label)}
          onFocus={() => (setFocusHdr(r.label), (kbPos.current = { stop: { header: r.label }, was: selectedId }))}
          onBlur={() => setFocusHdr((h) => (h === r.label ? null : h))}
          // 365 MailListGroupHeader: onContextMenu opens the Header action menu at the pointer.
          onContextMenu={
            headerMenu
              ? (e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  setHdrMenu({ label: r.label, at: { x: e.clientX, y: e.clientY } });
                }
              : undefined
          }
          onKeyDown={(e) => {
            // 365: Enter toggles, Right expands a collapsed group, Left collapses an expanded one; the menu key and
            // Shift+F10 open the menu (the generic keyboard context menu of the list).
            if (e.target !== e.currentTarget) return;
            // The menu opened from here has not taken the focus yet: Escape still closes it.
            if (e.key === 'Escape' && hdrMenu?.label === r.label) {
              e.stopPropagation();
              setHdrMenu(null);
              return;
            }
            if (e.key === 'Enter' || e.key === ' ' || (e.key === 'ArrowRight' && r.collapsed) || (e.key === 'ArrowLeft' && !r.collapsed)) {
              e.preventDefault();
              toggleGroup(r.label);
            } else if (headerMenu && (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10'))) {
              e.preventDefault();
              e.stopPropagation();
              const b = e.currentTarget.getBoundingClientRect();
              setHdrMenu({ label: r.label, at: { x: b.right - 36, y: b.top + 14 } });
            }
          }}
        >
          {r.collapsed ? <ChevronRight12Regular className={styles.chevron} /> : <ChevronDown12Regular className={styles.chevron} />}
          <div className={styles.headerLabel}>{r.label}</div>
          {headerMenu && (
            <span className={styles.headerMenuAt} onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()}>
              {headerMenu(r.label, hdrMenu?.label === r.label ? hdrMenu.at : undefined, () => setHdrMenu(null))}
            </span>
          )}
        </div>,
      );
    } else if (r.kind === 'child') {
      const row = messages.find((m) => m.id === r.parent);
      if (row)
        drawn.push(
          <ChildRow
            key={r.key}
            row={row}
            message={r.message}
            top={offsets[i]}
            selected={!checkMode && r.message.id === selectedId}
            folderName={r.message.parentFolderId !== row.parentFolderId ? folderNames.get(r.message.parentFolderId) : undefined}
            now={now}
            onClick={(p, c) => (onSelectChild ? onSelectChild(p, c) : onSelect(c.id))}
          />,
        );
    } else {
      const own = selectedId !== undefined && rowMessageIds(r.message).includes(selectedId);
      drawn.push(
        <MessageRow
          key={r.key}
          message={r.message}
          metrics={metrics}
          expanded={!!r.expanded}
          onToggleExpand={onToggleExpand}
          categories={categories}
          top={offsets[i]}
          selected={!checkMode && focusHdr === null && (r.message.id === selectedId || (own && !r.expanded))}
          checked={checked.has(r.message.id)}
          checkMode={checkMode}
          menuOpen={r.message.id === menuFor}
          now={now}
          highlight={highlight}
          onClickRow={clickRow}
          onToggleCheck={toggleCheck}
          onContextMenu={onContextMenu}
          dragIds={dragIds}
          onUpdate={onUpdate}
          onDelete={onDelete}
          swipeRight={swipeRight}
          swipeLeft={swipeLeft}
          onArchive={onArchive}
        />,
      );
    }
  }

  return (
    <div
      ref={viewport}
      className={styles.viewport}
      role="listbox"
      aria-label="Message list"
      aria-multiselectable
      tabIndex={0}
      onPointerDownCapture={() => (kbPos.current = null)}
      aria-activedescendant={selectedId ? `msg-${selectedId}` : undefined}
      onScroll={measure}
      onKeyDown={onKeyDown}
      data-testid="message-list"
    >
      <div className={styles.canvas} style={{ height: total + (hasMore ? metrics.height : 0) }}>
        {drawn}
        {hasMore && (
          <div className={styles.more} style={{ position: 'absolute', top: total, left: 0, right: 0 }}>
            <Spinner size="tiny" />
          </div>
        )}
      </div>
    </div>
  );
}
