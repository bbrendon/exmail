// The commands of one message (365's order: Reply, Reply all, Forward, Delete, Mark as read, Flag, ..., Report junk,
// Report phishing, Block, Print, View)
// in the reading pane ("More actions" of a message or of a card of a conversation): Delete,
// Mark as read / unread, Flag / Unflag, Categorize ▸, Report junk (Not junk in Junk Email), Print. Texts are Outlook's
// English locale. Pin / Unpin and Mark complete / Clear flag act on the message (PidTagRenewTime, PidTagFlagStatus).

import { useLocalPrefs } from '../settings/local';
import { Menu, MenuItem, MenuList, MenuPopover, MenuTrigger, ToolbarButton, ToolbarDivider, Tooltip, makeStyles } from '@fluentui/react-components';
import {
  ArrowDownload20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  Delete20Regular,
  Eye20Regular,
  Info20Regular,
  Open20Regular,
  PersonAvailable20Regular,
  PersonProhibited20Regular,
  ShieldError20Filled,
  Flag20Regular,
  FlagOff20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  MoreHorizontal20Regular,
  Print20Regular,
  ShieldCheckmark20Regular,
  ShieldError20Regular,
} from '@fluentui/react-icons';
import type { Message, MessagePatch, MessageSummary } from '../api/types';
import { shellVars, type ThemeName } from '../theme';
import { Submenu } from './organize/rowSubmenus';
import { AssignPolicySubmenu } from './AssignPolicy';
import type { MessageExtras } from './messageExtras';

const useStyles = makeStyles({
  more: { width: '28px', minWidth: '28px', height: '28px', padding: 0, fontSize: '14px', fontWeight: 600 },
  list: { minWidth: '199px' },
  answer: { width: '32px', minWidth: '32px', height: '28px', padding: 0, fontSize: '12px', fontWeight: 400 },
});

export interface MessageActions {
  onAnswer: (id: string, kind: 'reply' | 'replyAll' | 'forward') => void;
  onDelete: (ids: string[]) => void;
  onUpdate: (id: string, patch: MessagePatch) => void;
  /** Add or remove a category on messages. */
  onCategorize: (ids: string[], name: string, on: boolean) => void;
  onClearCategories: (ids: string[]) => void;
  /** New category (then applied to the messages). */
  onNewCategory: (ids: string[]) => void;
  onManageCategories: () => void;
  /** Report junk (`true`) / Not junk. */
  onJunk: (ids: string[], junk: boolean) => void;
  onPrint: (m: Message) => void;
  /** Move to Other / Focused, or "Always move" the sender (Inbox with Focused Inbox on; absent otherwise). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  /** Block sender, View > message details / source / open in a new window (messageExtras.tsx). */
  extras?: MessageExtras;
}

/** Fluent's Button does not pass `role` on: 365 marks Reply, Reply all and Forward as menuitems of the toolbar. Use as the Toolbar's `ref`. */
export const markAnswerButtons = (bar: HTMLElement | null) => {
  bar?.querySelectorAll('button[data-answer]').forEach((b) => b.setAttribute('role', 'menuitem'));
};

/** 365 (capture readingpane-actions): Reply, Reply all, Forward are 32x28 menuitems at 12px, then a divider. */
export function AnswerButtons({ onAnswer }: { onAnswer: (kind: 'reply' | 'replyAll' | 'forward') => void }) {
  const styles = useStyles();
  // Settings > Mail > Compose > Reply or Reply all (365 OptionsView `ReplyFull`, `IsReplyAllTheDefaultResponse`): the default response comes first.
  const replyAll = useLocalPrefs().replyAllDefault;
  const reply = ['Reply', <ArrowReply20Regular key="r" />, 'reply'] as const;
  const all = ['Reply all', <ArrowReplyAll20Regular key="a" />, 'replyAll'] as const;
  return (
    <>
      {([...(replyAll ? [all, reply] : [reply, all]), ['Forward', <ArrowForward20Regular key="f" />, 'forward'] as const] as const).map(([label, icon, kind]) => (
        <Tooltip key={kind} content={label} relationship="label">
          <ToolbarButton data-answer="" className={styles.answer} icon={icon} onClick={() => onAnswer(kind)} />
        </Tooltip>
      ))}
      <ToolbarDivider />
    </>
  );
}

export function MoreActionsMenu({ summary, message, inJunk, theme, actions }: { summary: MessageSummary; message?: Message; inJunk: boolean; theme: ThemeName; actions: MessageActions }) {
  const styles = useStyles();
  const id = summary.id;
  const flagged = summary.flag.flagStatus === 'flagged';
  const unread = !summary.isRead;
  const x = actions.extras;
  // 365 (capture menu-readingpane-more): Other reply actions, Delete, Mark as unread, Flag, Customize actions, Report junk,
  // Report phishing, Block, Print, View, Download, Advanced actions. Submenu items are `button`s there. Share to Teams,
  // Translate and Show in immersive reader are cloud only. Pin, Categorize, Rules and Move to Other stay on the row menu and the ribbon.
  return (
    <Menu positioning={{ autoSize: 'height', overflowBoundaryPadding: 8 }}>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="More message actions" relationship="label">
          <ToolbarButton className={styles.more} icon={<MoreHorizontal20Regular />} aria-label="More message actions" />
        </Tooltip>
      </MenuTrigger>
      <MenuPopover style={{ ...shellVars(theme), maxHeight: 'calc(100vh - 16px)', overflowY: 'auto' }}>
        <MenuList aria-label="More actions" className={styles.list}>
          {!summary.isDraft && (
            <Submenu label="Other reply actions" icon={<ArrowReply20Regular />} role="button">
              <MenuItem icon={<ArrowReply20Regular />} onClick={() => actions.onAnswer(id, 'reply')}>
                Reply
              </MenuItem>
              <MenuItem icon={<ArrowReplyAll20Regular />} onClick={() => actions.onAnswer(id, 'replyAll')}>
                Reply all
              </MenuItem>
              <MenuItem icon={<ArrowForward20Regular />} onClick={() => actions.onAnswer(id, 'forward')}>
                Forward
              </MenuItem>
            </Submenu>
          )}
          <MenuItem icon={<Delete20Regular />} onClick={() => actions.onDelete([id])}>
            Delete
          </MenuItem>
          <MenuItem icon={unread ? <MailRead20Regular /> : <MailUnread20Regular />} onClick={() => actions.onUpdate(id, { isRead: unread })}>
            {unread ? 'Mark as read' : 'Mark as unread'}
          </MenuItem>
          <MenuItem icon={flagged ? <FlagOff20Regular /> : <Flag20Regular />} onClick={() => actions.onUpdate(id, { flag: { flagStatus: flagged ? 'notFlagged' : 'flagged' } })}>
            {flagged ? 'Unflag' : 'Flag'}
          </MenuItem>
          {x?.automation && (
            <MenuItem icon={<span />} onClick={x.automation.setQuickActions}>
              Customize actions
            </MenuItem>
          )}
          {!summary.isDraft &&
            (inJunk ? (
              <MenuItem icon={<ShieldCheckmark20Regular />} onClick={() => actions.onJunk([id], false)}>
                Not junk
              </MenuItem>
            ) : (
              <>
                <MenuItem icon={<ShieldError20Regular />} onClick={() => actions.onJunk([id], true)}>
                  Report junk
                </MenuItem>
                {/* 365 reports phishing to Microsoft's service; exmail has none: it is Exchange's MarkAsJunk. */}
                <MenuItem icon={<ShieldError20Filled />} onClick={() => actions.onJunk([id], true)}>
                  Report phishing
                </MenuItem>
              </>
            ))}
          {x && !summary.isDraft && (
            <Submenu label="Block" icon={<PersonProhibited20Regular />} role="button">
              <MenuItem icon={<PersonProhibited20Regular />} onClick={() => x.onBlock([summary], true)}>
                Block sender
              </MenuItem>
              <MenuItem icon={<PersonAvailable20Regular />} onClick={() => x.onBlock([summary], false)}>
                Never block sender
              </MenuItem>
            </Submenu>
          )}
          <MenuItem icon={<Print20Regular />} disabled={!message} onClick={() => message && actions.onPrint(message)}>
            Print
          </MenuItem>
          {x && (
            <Submenu label="View" icon={<Eye20Regular />} role="button">
              <MenuItem icon={<Open20Regular />} onClick={() => x.onOpenWindow(summary)}>
                Open in new tab
              </MenuItem>
              <MenuItem icon={<Info20Regular />} onClick={() => x.onViewSource(summary)}>
                View message details
              </MenuItem>
            </Submenu>
          )}
          {x && (
            <Submenu label="Download" icon={<ArrowDownload20Regular />} role="button">
              <MenuItem icon={<ArrowDownload20Regular />} onClick={() => x.onDownload(summary)}>
                Download as EML
              </MenuItem>
              <MenuItem icon={<ArrowDownload20Regular />} onClick={() => x.onDownload(summary, 'msg')}>
                Download as MSG
              </MenuItem>
            </Submenu>
          )}
          {x && !summary.isDraft && (
            // 365 "Advanced actions": the items Exchange can do (see MessageMenu.tsx).
            <Submenu label="Advanced actions" icon={<MoreHorizontal20Regular />} role="button">
              <AssignPolicySubmenu kind="message" id={summary.id} onError={x.notify} role="button" />
              <MenuItem onClick={() => x.onCreateTask(summary)}>Create task</MenuItem>
            </Submenu>
          )}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}
