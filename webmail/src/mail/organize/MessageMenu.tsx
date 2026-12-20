// The right-click menu of message rows (analysis/95-webmail.md §2.6): a Fluent Menu at the pointer, 32px items with
// 20px icons coloured per command (Reply family #BB68C6 / #881798, Move #3595DE / #0078D4). Only commands exmail
// implements are shown, in the captured order: Reply, Reply all, Forward, Delete, Archive, Move ▸, Mark as read /
// unread, then Flag / Unflag (Flag sits in a run the capture elides; placed after Mark as read, where Outlook's
// read/flag tags are), Categorize ▸, then Report junk (Not junk in Junk Email) and Print. With several messages
// selected the commands act on all of them and the answers and Print are left out. Pin, Ignore and Mark complete
// follow Flag; Ignore acts on every selected row's conversation. Round 3 (§7.26): 365's order is Mark as read, Pin,
// Categorize, Flag, Rules (Manage rules / Create rule), Set quick actions; Round 5 (§7.30): Ignore is top level after Block, View = Open in new tab / View message details, Advanced actions = Create task; no Quick steps.

import { Menu, MenuDivider, MenuItem, MenuList, MenuPopover, makeStyles, type PositioningVirtualElement } from '@fluentui/react-components';
import {
  Archive20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  ArrowDownload20Regular,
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
  Add20Regular,
  Info20Regular,
  Open20Regular,
  PersonAvailable20Regular,
  MoreHorizontal20Regular,
  FlagOff20Regular,
  Pin20Regular,
  PinOff20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  ShieldCheckmark20Regular,
  ShieldError20Regular,
} from '@fluentui/react-icons';
import { useMemo, useState } from 'react';
import type { MailFolder, MessageSummary } from '../../api/types';
import { owa, shellVars, type ThemeName } from '../../theme';
import { AssignPolicySubmenu } from '../AssignPolicy';
import { CategorizeRowSubmenu, FlagRowSubmenu, FolderPickDialog, MoveCopySubmenu, NewFolderDialog, Submenu } from './rowSubmenus';
import { useEscapeToClose } from './useEscape';
import { senderAddress, type MessageExtras } from '../messageExtras';

const useStyles = makeStyles({
  list: { minWidth: '172px' },
  reply: { color: owa('menuReply') },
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
  /** Move to Other inbox / Always move (Focused Inbox on in the Inbox). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  /** Create a folder (Move > Create a new folder). */
  onCreateFolder?: (name: string) => Promise<MailFolder>;
  /** Copy, Rules, Block, Download, Find related, View (messageExtras.tsx). */
  extras?: MessageExtras;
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
  onNewCategory,
  onManageCategories,
  onJunk,
  onClassify,
  onCreateFolder,
  extras,
}: MessageMenuProps) {
  const styles = useStyles();
  const target = useMemo<PositioningVirtualElement | undefined>(
    () => (at ? { getBoundingClientRect: () => ({ x: at.x, y: at.y, top: at.y, left: at.x, bottom: at.y, right: at.x, width: 0, height: 0 }) as DOMRect } : undefined),
    [at],
  );
  // The dialogs of Move > Select a different folder / Create a new folder / Move all messages from... outlive the menu.
  const [dialog, setDialog] = useState<{ kind: 'pick' | 'new' | 'all'; copy: boolean; messages: MessageSummary[] } | null>(null);
  useEscapeToClose(at !== null, onClose);
  const dialogs = dialog && (
    <>
      {dialog.kind !== 'new' && (
        <FolderPickDialog
          title={dialog.kind === 'all' ? 'Move all messages from...' : dialog.copy ? 'Copy to folder' : 'Move to folder'}
          action={dialog.copy ? 'Copy' : 'Move'}
          folders={moveTargets}
          onClose={() => setDialog(null)}
          onPick={(f) => {
            const ms = dialog.messages;
            setDialog(null);
            if (dialog.kind === 'all') extras?.onRuleMove(ms[0], f.id, f.displayName);
            else if (dialog.copy) extras?.onCopy(ms.map((m) => m.id), f.id);
            else onMove(ms.map((m) => m.id), f.id);
          }}
        />
      )}
      {dialog.kind === 'new' && onCreateFolder && (
        <NewFolderDialog
          onClose={() => setDialog(null)}
          onCreate={async (name) => {
            const f = await onCreateFolder(name);
            const ids = dialog.messages.map((m) => m.id);
            if (dialog.copy) extras?.onCopy(ids, f.id);
            else onMove(ids, f.id);
          }}
        />
      )}
    </>
  );
  if (!at || messages.length === 0) return dialogs || null;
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
  const copyTargets = moveTargets;
  const auto = extras?.automation;
  const ignore = !!onIgnore && noDrafts && (!inDeleted || messages.some((m) => m.isIgnored === true));
  const single = !!extras && !!one && !one.isDraft;
  const targets = moveTargets.filter((f) => !messages.every((m) => m.parentFolderId === f.id));
  return (
    <>
    {dialogs}
    <Menu open onOpenChange={(_, d) => !d.open && onClose()} positioning={{ target, position: 'after', align: 'top', autoSize: 'height', overflowBoundaryPadding: 8 }}>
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
          <MoveCopySubmenu
            kind="move"
            onArchive={inArchive ? undefined : () => onArchive(ids)}
            messages={messages}
            folders={targets}
            onPick={(f) => onMove(ids, f.id)}
            onSelect={() => setDialog({ kind: 'pick', copy: false, messages })}
            onCreate={() => onCreateFolder && setDialog({ kind: 'new', copy: false, messages })}
            onClassify={onClassify && noDrafts ? onClassify : undefined}
            onMoveAll={extras && one && senderAddress(one) ? () => setDialog({ kind: 'all', copy: false, messages }) : undefined}
          />
          {extras && (
            <MoveCopySubmenu
              kind="copy"
              messages={messages}
              folders={copyTargets}
              onPick={(f) => extras.onCopy(ids, f.id)}
              onSelect={() => setDialog({ kind: 'pick', copy: true, messages })}
              onCreate={() => onCreateFolder && setDialog({ kind: 'new', copy: true, messages })}
              onClipboard={() => void navigator.clipboard?.writeText(messages.map((m) => [m.subject, m.from?.emailAddress.address ?? '', m.bodyPreview ?? ''].join('\n')).join('\n\n'))}
            />
          )}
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
            <CategorizeRowSubmenu messages={messages} onToggle={(name, on) => onCategorize(ids, name, on)} onNew={() => onNewCategory?.(ids)} onManage={() => onManageCategories?.()} />
          )}
          {auto && onComplete ? (
            <FlagRowSubmenu messages={messages} automation={auto} onComplete={(ms, complete) => onComplete(ms.map((m) => m.id), complete)} />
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
              <MenuItem icon={<Settings20Regular />} onClick={() => extras.onCreateRule()}>
                Manage rules
              </MenuItem>
              <MenuItem icon={<Add20Regular />} onClick={() => (auto ? auto.createRuleDialog(one) : extras.onCreateRule())}>
                Create rule
              </MenuItem>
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
            <Submenu label="Block" icon={<PersonProhibited20Regular />} minWidth={159}>
              <MenuItem icon={<PersonProhibited20Regular />} onClick={() => extras.onBlock(messages, true)}>
                Block sender
              </MenuItem>
              <MenuItem icon={<PersonAvailable20Regular />} onClick={() => extras.onBlock(messages, false)}>
                Never block sender
              </MenuItem>
            </Submenu>
          )}
          {ignore && (
            // 365: Ignore is a top-level item after Block (owa.mail.runtime `Ignore`); Deleted Items offers Stop ignoring.
            <MenuItem icon={<DismissCircle20Regular />} onClick={() => onIgnore(inDeleted ? messages.filter((m) => m.isIgnored === true) : messages, !stopIgnoring)}>
              {stopIgnoring ? 'Stop ignoring' : 'Ignore'}
            </MenuItem>
          )}
          {extras && one && (
            <>
              <MenuDivider />
              <Submenu label="Download" icon={<ArrowDownload20Regular />} minWidth={153}>
                <MenuItem icon={<ArrowDownload20Regular />} onClick={() => extras.onDownload(one)}>
                  Download as EML
                </MenuItem>
                <MenuItem icon={<ArrowDownload20Regular />} onClick={() => extras.onDownload(one, 'msg')}>
                  Download as MSG
                </MenuItem>
              </Submenu>
              <Submenu label="Find related" icon={<Search20Regular />}>
                <MenuItem disabled={!senderAddress(one)} onClick={() => extras.onFindRelated(one, 'sender')}>
                  Messages from this sender
                </MenuItem>
                <MenuItem onClick={() => extras.onFindRelated(one, 'conversation')}>Messages in this conversation</MenuItem>
              </Submenu>
              <Submenu label="View" icon={<Eye20Regular />} minWidth={199}>
                <MenuItem icon={<Open20Regular />} onClick={() => extras.onOpenWindow(one)}>
                  Open in new tab
                </MenuItem>
                <MenuItem icon={<Info20Regular />} onClick={() => extras.onViewSource(one)}>
                  View message details
                </MenuItem>
              </Submenu>
            </>
          )}
          {single && (
            // 365 "Advanced actions" (`Cmd9Ie`, last item): Assign policy (retention tags) and Create task; the rest is cloud.
            <Submenu label="Advanced actions" icon={<MoreHorizontal20Regular />} minWidth={145}>
              <AssignPolicySubmenu kind="message" id={one.id} onError={extras.notify} />
              <MenuItem onClick={() => extras.onCreateTask(one)}>Create task</MenuItem>
            </Submenu>
          )}
        </MenuList>
      </MenuPopover>
    </Menu>
    </>
  );
}
