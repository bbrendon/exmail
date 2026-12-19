// The commands of one message (365's order: Reply, Reply all, Forward, Delete, Mark as read, Flag, ..., Report junk,
// Report phishing, Block, Print, View)
// in the reading pane ("More actions" of a message or of a card of a conversation): Delete,
// Mark as read / unread, Flag / Unflag, Categorize ▸, Report junk (Not junk in Junk Email), Print. Texts are Outlook's
// English locale. Pin / Unpin and Mark complete / Clear flag act on the message (PidTagRenewTime, PidTagFlagStatus).

import { Menu, MenuDivider, MenuItem, MenuList, MenuPopover, MenuTrigger, ToolbarButton, Tooltip } from '@fluentui/react-components';
import {
  ArrowDownload20Regular,
  ArrowForward20Regular,
  Settings20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  Delete20Regular,
  Eye20Regular,
  PersonProhibited20Regular,
  ShieldError20Filled,
  Checkmark20Regular,
  Flag20Regular,
  FlagOff20Regular,
  Pin20Regular,
  PinOff20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  MoreHorizontal20Regular,
  Print20Regular,
  ShieldCheckmark20Regular,
  ShieldError20Regular,
  ArrowSwap20Regular,
} from '@fluentui/react-icons';
import type { Message, MessagePatch, MessageSummary } from '../api/types';
import { shellVars, type ThemeName } from '../theme';
import { CategorizeSubmenu } from './categories/Categorize';
import { FlagSubmenu } from './automation/FlagMenu';
import type { MessageExtras } from './messageExtras';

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

export function MoreActionsMenu({ summary, message, inJunk, theme, actions }: { summary: MessageSummary; message?: Message; inJunk: boolean; theme: ThemeName; actions: MessageActions }) {
  const id = summary.id;
  const flagged = summary.flag.flagStatus === 'flagged';
  const complete = summary.flag.flagStatus === 'complete';
  const pinned = summary.isPinned === true;
  const toOther = summary.inferenceClassification !== 'other';
  const auto = actions.extras?.automation;
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="More actions" relationship="label">
          <ToolbarButton icon={<MoreHorizontal20Regular />} aria-label="More actions" />
        </Tooltip>
      </MenuTrigger>
      <MenuPopover style={{ ...shellVars(theme), maxHeight: 'calc(100vh - 16px)', overflowY: 'auto' }}>
        <MenuList>
          {!summary.isDraft && (
            <>
              <MenuItem icon={<ArrowReply20Regular />} onClick={() => actions.onAnswer(id, 'reply')}>
                Reply
              </MenuItem>
              <MenuItem icon={<ArrowReplyAll20Regular />} onClick={() => actions.onAnswer(id, 'replyAll')}>
                Reply all
              </MenuItem>
              <MenuItem icon={<ArrowForward20Regular />} onClick={() => actions.onAnswer(id, 'forward')}>
                Forward
              </MenuItem>
              <MenuDivider />
            </>
          )}
          <MenuItem icon={<Delete20Regular />} onClick={() => actions.onDelete([id])}>
            Delete
          </MenuItem>
          <MenuItem icon={summary.isRead ? <MailUnread20Regular /> : <MailRead20Regular />} onClick={() => actions.onUpdate(id, { isRead: !summary.isRead })}>
            {summary.isRead ? 'Mark as unread' : 'Mark as read'}
          </MenuItem>
          {auto ? (
            <FlagSubmenu messages={[summary]} automation={auto} onComplete={(_, complete) => actions.onUpdate(id, { flag: { flagStatus: complete ? 'complete' : 'notFlagged' } })} />
          ) : (
            <>
              <MenuItem icon={flagged ? <FlagOff20Regular /> : <Flag20Regular />} onClick={() => actions.onUpdate(id, { flag: { flagStatus: flagged ? 'notFlagged' : 'flagged' } })}>
                {flagged ? 'Unflag' : 'Flag'}
              </MenuItem>
              {!complete && (
                <MenuItem icon={<Checkmark20Regular />} onClick={() => actions.onUpdate(id, { flag: { flagStatus: 'complete' } })}>
                  Mark complete
                </MenuItem>
              )}
              {(flagged || complete) && (
                <MenuItem icon={<FlagOff20Regular />} onClick={() => actions.onUpdate(id, { flag: { flagStatus: 'notFlagged' } })}>
                  Clear flag
                </MenuItem>
              )}
            </>
          )}
          <MenuItem icon={pinned ? <PinOff20Regular /> : <Pin20Regular />} onClick={() => actions.onUpdate(id, { isPinned: !pinned })}>
            {pinned ? 'Unpin' : 'Pin'}
          </MenuItem>
          <CategorizeSubmenu
            messages={[summary]}
            onToggle={(name, on) => actions.onCategorize([id], name, on)}
            onClear={() => actions.onClearCategories([id])}
            onNew={() => actions.onNewCategory([id])}
            onManage={actions.onManageCategories}
          />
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
          {actions.extras && !summary.isDraft && (
            <MenuItem icon={<PersonProhibited20Regular />} onClick={() => actions.extras?.onBlock([summary], true)}>
              Block sender
            </MenuItem>
          )}
          {actions.onClassify && !summary.isDraft && (
            <>
              <MenuItem icon={<ArrowSwap20Regular />} onClick={() => actions.onClassify?.([id], toOther, false)}>
                {toOther ? 'Move to Other' : 'Move to Focused'}
              </MenuItem>
              <MenuItem icon={<ArrowSwap20Regular />} onClick={() => actions.onClassify?.([id], toOther, true)}>
                {toOther ? 'Always move to Other' : 'Always move to Focused'}
              </MenuItem>
            </>
          )}
          {actions.extras?.automation && (
            <MenuItem icon={<Settings20Regular />} onClick={actions.extras.automation.setQuickActions}>
              Customize actions
            </MenuItem>
          )}
          <MenuItem icon={<Print20Regular />} disabled={!message} onClick={() => message && actions.onPrint(message)}>
            Print
          </MenuItem>
          {actions.extras && (
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <MenuItem icon={<Eye20Regular />}>View</MenuItem>
              </MenuTrigger>
              <MenuPopover style={shellVars(theme)}>
                <MenuList>
                  <MenuItem onClick={() => actions.extras?.onViewDetails(summary)}>View message details</MenuItem>
                  <MenuItem onClick={() => actions.extras?.onViewSource(summary)}>View message source</MenuItem>
                  <MenuItem onClick={() => actions.extras?.onOpenWindow(summary)}>Open in new window</MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
          )}
          {actions.extras && (
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <MenuItem icon={<ArrowDownload20Regular />}>Download</MenuItem>
              </MenuTrigger>
              <MenuPopover style={shellVars(theme)}>
                <MenuList>
                  <MenuItem onClick={() => actions.extras?.onDownload(summary)}>Download as EML</MenuItem>
                  <MenuItem onClick={() => actions.extras?.onDownloadHeaders(summary)}>Download headers</MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
          )}
          {actions.extras && !summary.isDraft && (
            // 365 "Advanced actions": the items Exchange can do (see MessageMenu.tsx).
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <MenuItem icon={<MoreHorizontal20Regular />}>Advanced actions</MenuItem>
              </MenuTrigger>
              <MenuPopover style={shellVars(theme)}>
                <MenuList>
                  <MenuItem onClick={() => (auto ? auto.createRuleDialog(summary) : actions.extras?.onCreateRule())}>Create rule</MenuItem>
                  <MenuItem onClick={() => actions.extras?.onFindRelated(summary, 'sender')}>Find related</MenuItem>
                  <MenuItem onClick={() => actions.extras?.onViewSource(summary)}>View message source</MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
          )}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}
