// The right-click menu of message rows (analysis/95-webmail.md §2.6): a Fluent Menu at the pointer, 32px items with
// 20px icons coloured per command (Reply family #BB68C6 / #881798, Move #3595DE / #0078D4). Only commands exmail
// implements are shown, in the captured order: Reply, Reply all, Forward, Delete, Archive, Move ▸, Mark as read /
// unread, then Flag / Unflag (Flag sits in a run the capture elides; placed after Mark as read, where Outlook's
// read/flag tags are), Categorize ▸, then Report junk (Not junk in Junk Email) and Print. With several messages
// selected the commands act on all of them and the answers and Print are left out. Pin, Ignore and Mark complete
// follow Flag; Ignore acts on every selected row's conversation. Round 3 (§7.26): 365's order is Mark as read, Pin,
// Categorize, Flag, Rules (Manage rules / Create rule), Set quick actions; Ignore moved into Advanced actions; no Quick steps.

import { Menu, MenuDivider, MenuItem, MenuList, MenuPopover, MenuTrigger, makeStyles, type PositioningVirtualElement } from '@fluentui/react-components';
import {
  Archive20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  ArrowSwap20Regular,
  ArrowDownload20Regular,
  Copy20Regular,
  Delete20Regular,
  Eye20Regular,
  FolderMail20Regular,
  PersonProhibited20Regular,
  Search20Regular,
  ShieldError20Filled,
  Checkmark20Regular,
  DismissCircle20Regular,
  Flag20Regular,
  Settings20Regular,
  MoreHorizontal20Regular,
  FlagOff20Regular,
  Pin20Regular,
  PinOff20Regular,
  Folder20Regular,
  FolderArrowRight20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  Print20Regular,
  ShieldCheckmark20Regular,
  ShieldError20Regular,
} from '@fluentui/react-icons';
import { useMemo, type ReactElement, type ReactNode } from 'react';
import type { MailFolder, MessageSummary } from '../../api/types';
import { owa, shellVars, type ThemeName } from '../../theme';
import { CategorizeSubmenu } from '../categories/Categorize';
import { FlagSubmenu } from '../automation/FlagMenu';
import { senderAddress, type MessageExtras } from '../messageExtras';

const useStyles = makeStyles({
  list: { minWidth: '172px' },
  reply: { color: owa('menuReply') },
  move: { color: owa('menuMove') },
  submenu: { maxHeight: '60vh', overflowY: 'auto' },
});

export interface MessageMenuActions {
  onAnswer: (m: MessageSummary, kind: 'reply' | 'replyAll' | 'forward') => void;
  onDelete: (ids: string[]) => void;
  onArchive: (ids: string[]) => void;
  onMove: (ids: string[], folderId: string) => void;
  onRead: (ids: string[], read: boolean) => void;
  onFlag: (ids: string[], flagged: boolean) => void;
  /** Mark complete (`true`) / Clear flag (`false`). */
  onComplete?: (ids: string[], complete: boolean) => void;
  /** Pin / Unpin. */
  onPin?: (ids: string[], pin: boolean) => void;
  /** Ignore the conversations of the messages (the caller asks first) / Stop ignoring. */
  onIgnore?: (ms: MessageSummary[], ignore: boolean) => void;
  onCategorize?: (ids: string[], name: string, on: boolean) => void;
  onClearCategories?: (ids: string[]) => void;
  onNewCategory?: (ids: string[]) => void;
  onManageCategories?: () => void;
  /** Report junk (`true`) / Not junk. */
  onJunk?: (ids: string[], junk: boolean) => void;
  onPrint?: (m: MessageSummary) => void;
  /** Move to Focused / Other (`other`), or "Always move" the sender (Inbox with Focused Inbox on). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  /** Copy, Rules, Block, Download, Find related, View (messageExtras.tsx). */
  extras?: MessageExtras;
}

/** A submenu of folders (Move, Copy, Rules > Always move messages from ...). */
function FolderSubmenu({ label, icon, folders, onPick, disabled }: { label: string; icon: ReactElement; folders: MailFolder[]; onPick: (f: MailFolder) => void; disabled?: boolean }) {
  const styles = useStyles();
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={icon} disabled={disabled || folders.length === 0}>
          {label}
        </MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList className={styles.submenu}>
          {folders.map((f) => (
            <MenuItem key={f.id} icon={<Folder20Regular />} onClick={() => onPick(f)}>
              {f.displayName}
            </MenuItem>
          ))}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function Submenu({ label, icon, children }: { label: string; icon?: ReactElement; children: ReactNode }) {
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={icon}>{label}</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>{children}</MenuList>
      </MenuPopover>
    </Menu>
  );
}

export interface MessageMenuProps extends MessageMenuActions {
  /** Where the menu opens (the pointer), or null when closed. */
  at: { x: number; y: number } | null;
  /** The messages the commands act on (the right-clicked one, or the selection it belongs to). */
  messages: MessageSummary[];
  moveTargets: MailFolder[];
  /** The folder shown (Archive hides "Archive"). */
  currentFolder?: MailFolder;
  /** Menus render in a portal outside the page's CSS variables: they are set again on the popover. */
  theme: ThemeName;
  onClose: () => void;
}

export function MessageMenu({
  at,
  messages,
  moveTargets,
  currentFolder,
  theme,
  onClose,
  onAnswer,
  onDelete,
  onArchive,
  onMove,
  onRead,
  onFlag,
  onComplete,
  onPin,
  onIgnore,
  onCategorize,
  onClearCategories,
  onNewCategory,
  onManageCategories,
  onJunk,
  onPrint,
  onClassify,
  extras,
}: MessageMenuProps) {
  const styles = useStyles();
  const target = useMemo<PositioningVirtualElement | undefined>(
    () => {
      if (!at) return undefined;
      // The menu opens at the pointer but is moved up so that all of it fits (365 does not scroll its row menu): about 32px
      // an item; a menu taller than the window scrolls.
      // 120px stay free below it for the submenu of its last items. The height is a guess from the item count.
      const est = 40 + 32 * (messages.length === 1 ? 22 : 18);
      const y = Math.max(8, Math.min(at.y, window.innerHeight - 8 - est - 120));
      return { getBoundingClientRect: () => ({ x: at.x, y, top: y, left: at.x, bottom: y, right: at.x, width: 0, height: 0 }) as DOMRect };
    },
    [at, messages.length],
  );
  if (!at || messages.length === 0) return null;
  const ids = messages.map((m) => m.id);
  const one = messages.length === 1 ? messages[0] : undefined;
  const anyUnread = messages.some((m) => !m.isRead);
  const anyUnflagged = messages.some((m) => m.flag.flagStatus !== 'flagged');
  const anyNotComplete = messages.some((m) => m.flag.flagStatus !== 'complete');
  const anyFlagState = messages.some((m) => m.flag.flagStatus !== 'notFlagged');
  const anyUnpinned = messages.some((m) => m.isPinned !== true);
  const inDeleted = currentFolder?.wellKnownName === 'deleteditems';
  const inArchive = currentFolder?.wellKnownName === 'archive';
  const inJunk = currentFolder?.wellKnownName === 'junkemail';
  const noDrafts = messages.every((m) => !m.isDraft);
  // In Deleted Items the command undoes an Ignore; elsewhere it ignores.
  const stopIgnoring = inDeleted && messages.some((m) => m.isIgnored === true);
  // Focused messages offer Other, the others offer Focused.
  const toOther = messages.every((m) => m.inferenceClassification !== 'other');
  const copyTargets = moveTargets;
  const auto = extras?.automation;
  const targets = moveTargets.filter((f) => !messages.every((m) => m.parentFolderId === f.id));
  return (
    <Menu open onOpenChange={(_, d) => !d.open && onClose()} positioning={{ target, position: 'below', align: 'start' }}>
      <MenuPopover data-testid="message-menu" style={{ ...shellVars(theme), maxHeight: 'calc(100vh - 16px)', overflowY: 'auto' }}>
        <MenuList className={styles.list}>
          {one && !one.isDraft && (
            <>
              <MenuItem icon={<ArrowReply20Regular className={styles.reply} />} onClick={() => onAnswer(one, 'reply')}>
                Reply
              </MenuItem>
              <MenuItem icon={<ArrowReplyAll20Regular className={styles.reply} />} onClick={() => onAnswer(one, 'replyAll')}>
                Reply all
              </MenuItem>
              <MenuItem icon={<ArrowForward20Regular className={styles.reply} />} onClick={() => onAnswer(one, 'forward')}>
                Forward
              </MenuItem>
            </>
          )}
          <MenuItem icon={<Delete20Regular />} onClick={() => onDelete(ids)}>
            Delete
          </MenuItem>
          {!inArchive && (
            <MenuItem icon={<Archive20Regular />} onClick={() => onArchive(ids)}>
              Archive
            </MenuItem>
          )}
          <FolderSubmenu label="Move" icon={<FolderArrowRight20Regular className={styles.move} />} folders={targets} onPick={(f) => onMove(ids, f.id)} />
          {extras && <FolderSubmenu label="Copy" icon={<Copy20Regular className={styles.move} />} folders={copyTargets} onPick={(f) => extras.onCopy(ids, f.id)} />}
          <MenuDivider />
          <MenuItem icon={anyUnread ? <MailRead20Regular /> : <MailUnread20Regular />} onClick={() => onRead(ids, anyUnread)}>
            {anyUnread ? 'Mark as read' : 'Mark as unread'}
          </MenuItem>
          {onPin && (
            <MenuItem icon={anyUnpinned ? <Pin20Regular /> : <PinOff20Regular />} onClick={() => onPin(ids, anyUnpinned)}>
              {anyUnpinned ? 'Pin' : 'Unpin'}
            </MenuItem>
          )}
          {onCategorize && (
            <CategorizeSubmenu
              messages={messages}
              onToggle={(name, on) => onCategorize(ids, name, on)}
              onClear={() => onClearCategories?.(ids)}
              onNew={() => onNewCategory?.(ids)}
              onManage={() => onManageCategories?.()}
            />
          )}
          {auto && onComplete ? (
            <FlagSubmenu messages={messages} automation={auto} onComplete={(ms, complete) => onComplete(ms.map((m) => m.id), complete)} />
          ) : (
            <>
              <MenuItem icon={anyUnflagged ? <Flag20Regular /> : <FlagOff20Regular />} onClick={() => onFlag(ids, anyUnflagged)}>
                {anyUnflagged ? 'Flag' : 'Unflag'}
              </MenuItem>
              {onComplete && anyNotComplete && (
                <MenuItem icon={<Checkmark20Regular />} onClick={() => onComplete(ids, true)}>
                  Mark complete
                </MenuItem>
              )}
              {onComplete && anyFlagState && (
                <MenuItem icon={<FlagOff20Regular />} onClick={() => onComplete(ids, false)}>
                  Clear flag
                </MenuItem>
              )}
            </>
          )}
          {extras && one && !one.isDraft && (
            // 365 (owa.mail.runtime "Manage rules" `LwJzWc`, "Create rule"): the first opens the Rules page, the second the
            // small "Create a rule" dialog for the sender.
            <Submenu label="Rules" icon={<FolderMail20Regular />}>
              <MenuItem onClick={() => extras.onCreateRule()}>Manage rules</MenuItem>
              <MenuItem onClick={() => (auto ? auto.createRuleDialog(one) : extras.onCreateRule())}>Create rule</MenuItem>
            </Submenu>
          )}
          {auto && (
            <MenuItem icon={<Settings20Regular />} onClick={auto.setQuickActions}>
              Set quick actions
            </MenuItem>
          )}
          {onJunk && noDrafts && (
            <>
              <MenuDivider />
              {inJunk ? (
                <MenuItem icon={<ShieldCheckmark20Regular />} onClick={() => onJunk(ids, false)}>
                  Not junk
                </MenuItem>
              ) : (
                <>
                  <MenuItem icon={<ShieldError20Regular />} onClick={() => onJunk(ids, true)}>
                    Report junk
                  </MenuItem>
                  {/* 365 sends a phishing report to Microsoft's service; exmail has none: it is Exchange's MarkAsJunk. */}
                  <MenuItem icon={<ShieldError20Filled />} onClick={() => onJunk(ids, true)}>
                    Report phishing
                  </MenuItem>
                </>
              )}
            </>
          )}
          {extras && noDrafts && (
            <Submenu label="Block" icon={<PersonProhibited20Regular />}>
              <MenuItem onClick={() => extras.onBlock(messages, true)}>Block sender</MenuItem>
              <MenuItem onClick={() => extras.onBlock(messages, false)}>Never block sender</MenuItem>
            </Submenu>
          )}
          {extras && one && (
            <>
              <MenuDivider />
              <Submenu label="Download" icon={<ArrowDownload20Regular />}>
                <MenuItem onClick={() => extras.onDownload(one)}>Download as EML</MenuItem>
                <MenuItem onClick={() => extras.onDownloadHeaders(one)}>Download headers</MenuItem>
              </Submenu>
              <Submenu label="Find related" icon={<Search20Regular />}>
                <MenuItem disabled={!senderAddress(one)} onClick={() => extras.onFindRelated(one, 'sender')}>
                  Messages from this sender
                </MenuItem>
                <MenuItem onClick={() => extras.onFindRelated(one, 'conversation')}>Messages in this conversation</MenuItem>
              </Submenu>
              <Submenu label="View" icon={<Eye20Regular />}>
                <MenuItem onClick={() => extras.onViewDetails(one)}>View message details</MenuItem>
                <MenuItem onClick={() => extras.onViewSource(one)}>View message source</MenuItem>
                <MenuItem onClick={() => extras.onOpenWindow(one)}>Open in new window</MenuItem>
              </Submenu>
            </>
          )}
          {onClassify && noDrafts && (
            <>
              <MenuDivider />
              <MenuItem icon={<ArrowSwap20Regular />} onClick={() => onClassify(ids, toOther, false)}>
                {toOther ? 'Move to Other' : 'Move to Focused'}
              </MenuItem>
              <MenuItem icon={<ArrowSwap20Regular />} onClick={() => onClassify(ids, toOther, true)}>
                {toOther ? 'Always move to Other' : 'Always move to Focused'}
              </MenuItem>
            </>
          )}
          {(() => {
            // 365 "Advanced actions" (`Cmd9Ie`): its items are not in the saved bundles (they come from the service);
            // the ones Exchange can do are here: Ignore (on every selected row, §7.10), and for one message Create rule
            // and View source.
            const ignore = onIgnore && noDrafts && (!inDeleted || messages.some((m) => m.isIgnored === true));
            const single = extras && one && !one.isDraft;
            if (!ignore && !single) return null;
            return (
              <Submenu label="Advanced actions" icon={<MoreHorizontal20Regular />}>
                {ignore && (
                  <MenuItem icon={<DismissCircle20Regular />} onClick={() => onIgnore(inDeleted ? messages.filter((m) => m.isIgnored === true) : messages, !stopIgnoring)}>
                    {stopIgnoring ? 'Stop ignoring' : 'Ignore'}
                  </MenuItem>
                )}
                {single && <MenuItem onClick={() => (auto ? auto.createRuleDialog(one) : extras.onCreateRule())}>Create rule</MenuItem>}
                {single && <MenuItem onClick={() => extras.onViewSource(one)}>View message source</MenuItem>}
              </Submenu>
            );
          })()}
          {one && onPrint && (
            <MenuItem icon={<Print20Regular />} onClick={() => onPrint(one)}>
              Print
            </MenuItem>
          )}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}
