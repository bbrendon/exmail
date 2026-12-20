// The Simplified ribbon of Mail (analysis/95-webmail.md §2.2): 76px; a first row with the navigation pane toggle, File
// and the Home / View / Help tabs, then the command row of the selected tab. Commands that do not fit go into "More
// options" (Fluent Overflow). Commands that have no implementation yet (File, Help, ...) are shown disabled. Delete,
// Archive, Move to, Mark as read/unread and Flag act on the ticked messages (multi-select), else the open one.
// While a message is being written the tab list gains Message, Insert, Format text and Options (§2.7), which act on the
// compose form; the pop-out window shows only those (`composeOnly`). The Classic layout (ClassicRibbon.tsx, §2.3) shows
// the same commands in groups; the chevron at the right end of the command row switches the layout (kept in the
// browser's settings, settings/local.ts).

import {
  Button,
  Menu,
  MenuDivider,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Overflow,
  OverflowItem,
  Tab,
  TabList,
  Toolbar,
  ToolbarButton,
  ToolbarDivider,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
  useIsOverflowGroupVisible,
  useIsOverflowItemVisible,
  useOverflowMenu,
} from '@fluentui/react-components';
import {
  Archive20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  Board20Regular,
  Compose20Regular,
  Delete20Regular,
  Flag20Filled,
  Flag20Regular,
  ChevronDown16Regular,
  Broom20Regular,
  FlashPlay20Regular,
  FolderArrowRight20Regular,
  Keyboard20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  MoreHorizontal20Regular,
  Navigation20Regular,
  PanelLeft20Regular,
  Pin20Regular,
  PinOff20Regular,
  QuestionCircle20Regular,
  Settings20Regular,
  ShieldCheckmark20Regular,
  ShieldError20Regular,
  ChatMultiple20Regular,
  TagMultiple20Regular,
  CalendarAdd20Regular,
  DismissCircle20Regular,
  FolderMail20Regular,
  PersonProhibited20Regular,
  Print20Regular,
  ShieldError20Filled,
  TextDensity20Regular,
  ZoomIn20Regular,
  ZoomOut20Regular,
} from '@fluentui/react-icons';
import {
  ArrowDown20Regular,
  ArrowRedo20Regular,
  CalendarClock20Regular,
  LockClosed20Regular,
  Eye20Regular,
  MailCheckmark20Regular,
  ArrowUndo20Regular,
  Attach20Regular,
  Checkmark16Regular,
  Dismiss20Regular,
  Highlight20Regular,
  Image20Regular,
  Table20Regular,
  TableSettings20Regular,
  Emoji20Regular,
  Important20Regular,
  Link20Regular,
  TextAlignLeft20Regular,
  TextBold20Regular,
  TextBulletListLtr20Regular,
  TextClearFormatting20Regular,
  TextColor20Regular,
  TextFontSize20Regular,
  TextIndentDecreaseLtr20Regular,
  TextIndentIncreaseLtr20Regular,
  TextItalic20Regular,
  TextNumberListLtr20Regular,
  TextStrikethrough20Regular,
  TextUnderline20Regular,
  ClipboardPaste20Regular,
  PaintBrush20Regular,
  Signature20Regular,
  TextFont20Regular,
  PersonMail20Regular,
} from '@fluentui/react-icons';
import { Fragment, useEffect, useState, type ReactElement } from 'react';
import type { MailFolder, MessageSummary } from '../api/types';
import { owa } from '../theme';
import { useSettings } from '../settings/context';
import { saveLocalPrefs, useLocalPrefs } from '../settings/local';
import { flagEntries } from './automation/FlagMenu';
import { ClassicRow, LayoutSwitcher, QuickStepGallery, SimpleRow, type CGroup, type CItem } from './ClassicRibbon';
import { MoveDialog, MoveMenu } from './MoveMenu';
import { composeClassic, helpGroups, helpSimple, homeGroups, homeSimple, viewGroups, viewSimple, type HomeParts } from './classicMail';
import type { ComposeController } from './compose/Compose';
import { COMMANDS, FONT_COLORS, FONT_NAMES, FONT_SIZES, HIGHLIGHT_COLORS, type EditorCommand } from './compose/editor';
import type { Sensitivity } from '../api/types';
import { RibbonKeytips } from './keytips';
import type { MessageExtras } from './messageExtras';
import { stepZoom, ZOOM_STEPS } from './readingView';
import type { Density } from '../settings/local';

const useStyles = makeStyles({
  root: { height: '76px', flexShrink: 0, marginRight: '8px', display: 'flex', flexDirection: 'column', minWidth: 0 },
  row1: { height: '31px', display: 'flex', alignItems: 'center', paddingLeft: '8px', gap: '0' },
  hamburger: { minWidth: '40px', width: '40px', height: '32px', marginLeft: '6px', padding: '3px 10px', justifyContent: 'flex-start', position: 'relative', fontSize: '14px', fontWeight: tokens.fontWeightSemibold },
  file: { minWidth: 'auto', height: '31px', padding: '0 10px', marginLeft: '3px', fontWeight: tokens.fontWeightRegular },
  tabs: { padding: 0 },
  tab: {
    padding: '6px',
    margin: '2px',
    borderRadius: tokens.borderRadiusMedium,
    height: '27px',
    fontSize: '14px',
  },
  row2: { marginTop: '9px', height: '32px', display: 'flex', alignItems: 'center', paddingLeft: '12px', minWidth: 0, gap: tokens.spacingHorizontalXS },
  toolbar: { flex: 1, minWidth: 0, padding: 0, overflow: 'hidden', flexWrap: 'nowrap' },
  item: { display: 'inline-flex', flexShrink: 0 },
  command: { whiteSpace: 'nowrap', fontWeight: tokens.fontWeightRegular },
  blue: { '& svg': { color: owa('customBlueForeground1') } },
  // "New mail": the brand split button.
  newMail: { flexShrink: 0 },
  newMailPrimary: { whiteSpace: 'nowrap' },
  divider: { flexShrink: 0 },
  menuItem: {
    minHeight: '32px',
    paddingLeft: '10px',
    paddingRight: '16px',
    columnGap: 0,
    '& .fui-MenuItem__icon': { width: '30px', height: '20px', margin: 0 },
    '& .fui-MenuItem__content': { padding: 0, fontSize: '14px', lineHeight: '19px' },
  },
  menuSlot: { display: 'inline-flex', alignItems: 'center', width: '30px', height: '20px', fontStyle: 'normal' },
  swatch: { display: 'inline-block', width: '16px', height: '16px', borderRadius: '2px', border: `1px solid ${tokens.colorNeutralStroke1}`, boxSizing: 'border-box' },
});

export type RibbonTab = 'home' | 'view' | 'help' | 'message' | 'insert' | 'format' | 'options';

export interface MenuEntry {
  id: string;
  label: string;
  onClick: () => void;
  icon?: ReactElement;
  checked?: boolean;
  /** Drawn as a radio item (365's Flag menu: `menuitemradio`, not checked). */
  radio?: boolean;
  /** A divider before the item. */
  dividerBefore?: boolean;
  disabled?: boolean;
}

export interface Command {
  id: string;
  group: string;
  label: string;
  icon: ReactElement;
  disabled?: boolean;
  onClick?: () => void;
  /** Double-click (the format painter's sticky mode). */
  onDoubleClick?: () => void;
  /** A command with a menu (Move to, Font size, ...). */
  menu?: MenuEntry[];
  pressed?: boolean;
  blue?: boolean;
  /** Shown as an icon with a tooltip (the formatting commands, as Outlook's Simplified ribbon does). */
  iconOnly?: boolean;
  /** Shown as a large button in the Classic layout (a 32px icon over the label). */
  large?: boolean;
}

export interface MailRibbonProps {
  navOpen: boolean;
  onToggleNav: () => void;
  /** The open message, if any (Reply, Reply all, Forward). */
  message?: MessageSummary;
  /** The messages the commands act on: the ticked ones, else the open one. */
  selection?: MessageSummary[];
  /** Folders the messages can be moved to. */
  moveTargets: MailFolder[];
  /** Move > Create new folder (answers the folder). */
  onCreateFolder?: (name: string) => Promise<MailFolder | undefined>;
  /** Move > Move to Other inbox (Focused Inbox on). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  onDelete: (ids: string[]) => void;
  onMove: (ids: string[], destinationId: string) => void;
  /** Mark as read when any of them is unread, else as unread. */
  onToggleRead: (ms: MessageSummary[]) => void;
  /** Flag when any of them is not flagged, else unflag. */
  onToggleFlag: (ms: MessageSummary[]) => void;
  /** Mark complete (the flag's third state). */
  onComplete?: (ms: MessageSummary[]) => void;
  /** Clear flag (Flag menu). */
  onClearFlag?: (ms: MessageSummary[]) => void;
  /** Pin when any of them is not pinned, else unpin. */
  onTogglePin?: (ms: MessageSummary[]) => void;
  /** Move to Archive (made on first use). */
  onArchive?: (ids: string[]) => void;
  /** The folder shown is Archive (Archive is then disabled). */
  inArchive?: boolean;
  /** New mail (the split button and its menu). */
  onNewMail?: () => void;
  /** New > Event: the calendar's new event form. */
  onNewEvent?: () => void;
  onAnswer?: (m: MessageSummary, kind: 'reply' | 'replyAll' | 'forward') => void;
  /** The compose form being written, if any: adds the Message / Insert / Format text tabs. */
  compose?: ComposeController | null;
  /** The pop-out window: only the compose tabs. */
  composeOnly?: boolean;
  /** Report junk (`true`) / Not junk of the messages. */
  onJunk?: (ids: string[], junk: boolean) => void;
  /** The folder shown is Junk Email (Report offers Not junk). */
  inJunk?: boolean;
  /** The entries of Categorize for the messages (categories, New / Clear / Manage). */
  categorize?: MenuEntry[];
  /** Help > Keyboard shortcuts. */
  onShortcuts?: () => void;
  /** Block, Rules (messageExtras.tsx), File > Download / Open in new window. */
  extras?: MessageExtras;
  /** Ignore / Stop ignoring the conversations of the messages (the caller asks first). */
  onIgnore?: (ms: MessageSummary[], ignore: boolean) => void;
  onPrint?: (m: MessageSummary) => void;
  /** Mark all as read in the folder shown. */
  onMarkAllRead?: () => void;
  /** Reply with meeting (a new event with the message's subject and people). */
  onMeeting?: (m: MessageSummary) => void;
  /** Undo the last Delete / Move / Mark as read; `label` names it, none: nothing to undo. */
  undo?: { label?: string; run: () => void };
  /** File > Settings. */
  onSettings?: () => void;
  /** View: Zoom, Light Reading Pane, Density (kept in the browser). */
  viewOptions?: {
    zoom: number;
    onZoom: (percent: number) => void;
    light: boolean;
    onLight: (on: boolean) => void;
    density: Density;
    onDensity: (d: Density) => void;
    preview?: boolean;
    onPreview?: (on: boolean) => void;
  };
  /** View > Layout: the reading pane and conversation view. */
  layout?: {
    readingPane: 'right' | 'bottom' | 'off';
    onReadingPane: (p: 'right' | 'bottom' | 'off') => void;
    conversationView: boolean;
    onConversationView: (on: boolean) => void;
  };
}

function entryIcon(e: MenuEntry): ReactElement | undefined {
  return e.icon ?? (e.checked !== undefined ? <span style={{ visibility: e.checked ? 'visible' : 'hidden', display: 'inline-flex' }}><Checkmark16Regular /></span> : undefined);
}

/** A ribbon dropdown's item as 365 draws it (capture menu-ribbon-*, menu-new): 32px high, a 30px icon slot 10px from the
 *  left (filled or empty), the 14px label after it and 16px to the right. */
export function RibbonMenuSlot({ icon }: { icon?: ReactElement }) {
  const styles = useStyles();
  return (
    <i data-icon-name="slot" className={styles.menuSlot}>
      {icon}
    </i>
  );
}

export function MenuEntries({ entries }: { entries: MenuEntry[] }) {
  const styles = useStyles();
  return (
    <>
      {entries.map((m) => (
        <Fragment key={m.id}>
          {m.dividerBefore && <MenuDivider />}
        <MenuItem
          className={styles.menuItem}
          icon={<RibbonMenuSlot icon={entryIcon(m)} />}
          onClick={m.onClick}
          disabled={m.disabled}
          secondaryContent={m.icon && m.checked ? <Checkmark16Regular /> : undefined}
          {...(m.radio ? { role: 'menuitemradio', 'aria-checked': m.checked ?? false } : m.checked !== undefined ? { role: 'menuitemcheckbox', 'aria-checked': m.checked } : {})}
        >
          {m.label}
        </MenuItem>
        </Fragment>
      ))}
    </>
  );
}

/** Keeps the editor's selection: ribbon buttons do not take the focus on press (menu triggers do; the compose form
 * restores its saved selection before a menu command). */
const keepFocus = (e: { preventDefault: () => void }) => e.preventDefault();

function OverflowMenuItem({ command }: { command: Command }) {
  const visible = useIsOverflowItemVisible(command.id);
  if (visible) return null;
  if (command.menu) {
    return (
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <MenuItem icon={command.icon} disabled={command.disabled || command.menu.length === 0}>
            {command.label}
          </MenuItem>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuEntries entries={command.menu} />
          </MenuList>
        </MenuPopover>
      </Menu>
    );
  }
  return (
    <MenuItem icon={command.icon} disabled={command.disabled} onClick={command.onClick}>
      {command.label}
    </MenuItem>
  );
}

function MoreOptions({ commands, extra }: { commands: Command[]; extra?: MenuEntry[] }) {
  const { ref, isOverflowing } = useOverflowMenu<HTMLButtonElement>();
  const hasExtra = !!extra && extra.length > 0;
  return (
    <Menu hasCheckmarks={hasExtra}>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="More options" relationship="label">
          <ToolbarButton ref={ref} icon={<MoreHorizontal20Regular />} disabled={!isOverflowing && !hasExtra} />
        </Tooltip>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          {commands.map((c) => (
            <OverflowMenuItem key={c.id} command={c} />
          ))}
          {hasExtra && <MenuEntries entries={extra} />}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function GroupDivider({ group }: { group: string }) {
  const styles = useStyles();
  const visible = useIsOverflowGroupVisible(group);
  if (visible === 'hidden') return null;
  return <ToolbarDivider className={styles.divider} />;
}

function CommandButton({ command: c }: { command: Command }) {
  const styles = useStyles();
  const className = mergeClasses(styles.command, c.blue && styles.blue);
  if (c.menu) {
    return (
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <ToolbarButton
            className={className}
            icon={c.icon}
            disabled={c.disabled || c.menu.length === 0}
            aria-label={c.iconOnly ? c.label : undefined}
            title={c.iconOnly ? c.label : undefined}
          >
            {c.iconOnly ? undefined : c.label}
          </ToolbarButton>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuEntries entries={c.menu} />
          </MenuList>
        </MenuPopover>
      </Menu>
    );
  }
  if (c.iconOnly) {
    return (
      <Tooltip content={c.label} relationship="label">
        <ToolbarButton className={className} icon={c.icon} disabled={c.disabled} onClick={c.onClick} onDoubleClick={c.onDoubleClick} aria-pressed={c.pressed} onMouseDown={keepFocus} />
      </Tooltip>
    );
  }
  return (
    <ToolbarButton className={className} icon={c.icon} disabled={c.disabled} onClick={c.onClick} onDoubleClick={c.onDoubleClick} aria-pressed={c.pressed} onMouseDown={keepFocus}>
      {c.label}
    </ToolbarButton>
  );
}

function CommandRow({ commands, label, extra }: { commands: Command[]; label: string; extra?: MenuEntry[] }) {
  const styles = useStyles();
  const groups: string[] = [];
  for (const c of commands) if (!groups.includes(c.group)) groups.push(c.group);
  return (
    <Overflow padding={40}>
      <Toolbar className={styles.toolbar} aria-label={label}>
        {groups.map((g, gi) => [
          ...commands
            .filter((c) => c.group === g)
            .map((c) => (
              <OverflowItem key={c.id} id={c.id} groupId={g}>
                <div className={styles.item}>
                  <CommandButton command={c} />
                </div>
              </OverflowItem>
            )),
          gi < groups.length - 1 ? <GroupDivider key={`d:${g}`} group={g} /> : null,
        ])}
        <MoreOptions commands={commands} extra={extra} />
      </Toolbar>
    </Overflow>
  );
}

/** The compose tabs' commands. */
function composeCommands(c: ComposeController, swatch: string) {
  const fmt = (cmd: EditorCommand, icon: ReactElement, group: string): Command => ({
    id: cmd,
    group,
    label: COMMANDS[cmd].label,
    icon,
    onClick: () => c.exec(cmd),
    pressed: COMMANDS[cmd].toggle ? !!c.states[cmd] : undefined,
    iconOnly: true,
  });
  const colors = (which: 'font' | 'highlight') =>
    (which === 'font' ? FONT_COLORS : HIGHLIGHT_COLORS).map((s) => ({
      id: `${which}:${s.name}`,
      label: s.name,
      icon: <span className={swatch} style={{ background: s.color === 'inherit' ? 'linear-gradient(135deg, #000 50%, #fff 50%)' : s.color }} />,
      onClick: () => c.color(which, s.color),
    }));
  const fontSize: Command = {
    id: 'fontsize',
    group: 'font',
    label: 'Font size',
    icon: <TextFontSize20Regular />,
    menu: FONT_SIZES.map((pt) => ({ id: `size:${pt}`, label: String(pt), onClick: () => c.fontSize(pt) })),
  };
  const fontName: Command = {
    id: 'fontname',
    group: 'basic',
    label: 'Font',
    icon: <TextFont20Regular />,
    menu: FONT_NAMES.map((n) => ({ id: `font:${n}`, label: n, onClick: () => c.fontName(n) })),
  };
  const fontSizeBasic: Command = { ...fontSize, id: 'fontsize-basic', group: 'basic' };
  const paste: Command = {
    id: 'paste',
    group: 'clipboard',
    label: 'Paste',
    icon: <ClipboardPaste20Regular />,
    large: true,
    menu: [
      { id: 'paste-formatted', label: 'Paste', icon: <ClipboardPaste20Regular />, onClick: () => c.paste('formatted') },
      { id: 'paste-text', label: 'Paste as plain text', onClick: () => c.paste('text') },
    ],
  };
  const painter: Command = { id: 'painter', group: 'clipboard', label: 'Format painter', icon: <PaintBrush20Regular />, pressed: c.formatPainter, onClick: () => c.toggleFormatPainter(), onDoubleClick: () => c.toggleFormatPainter(true) };
  const signature: Command = {
    id: 'signature',
    group: 'insert',
    label: 'Signature',
    icon: <Signature20Regular />,
    menu: [
      ...(c.signature.trim() ? [{ id: 'sig-insert', label: 'Signature', icon: <Signature20Regular />, onClick: c.insertSignature }] : [{ id: 'sig-none', label: 'No signature set', disabled: true, onClick: () => undefined }]),
      ...(c.editSignatures ? [{ id: 'sig-edit', label: 'Signatures...', onClick: c.editSignatures }] : []),
    ],
  };
  const showFrom: Command = { id: 'show-from', group: 'show', label: 'Show From', icon: <PersonMail20Regular />, pressed: c.showFrom, onClick: () => c.setShowFrom(!c.showFrom) };
  const fontColor: Command = { id: 'fontcolor', group: 'font', label: 'Font color', icon: <TextColor20Regular />, menu: colors('font'), iconOnly: true };
  const highlight: Command = { id: 'highlight', group: 'font', label: 'Highlight', icon: <Highlight20Regular />, menu: colors('highlight'), iconOnly: true };
  const align: Command = {
    id: 'align',
    group: 'paragraph',
    label: 'Alignment',
    icon: <TextAlignLeft20Regular />,
    menu: (['alignLeft', 'alignCenter', 'alignRight', 'justify'] as const).map((a) => ({ id: a, label: COMMANDS[a].label, checked: !!c.states[a], onClick: () => c.exec(a) })),
  };
  const attach: Command = { id: 'attach', group: 'insert', label: 'Attach file', icon: <Attach20Regular />, onClick: c.attachFile, blue: true };
  const link: Command = { id: 'link', group: 'insert', label: 'Link', icon: <Link20Regular />, onClick: c.insertLink };
  const pictures: Command = { id: 'pictures', group: 'insert', label: 'Pictures', icon: <Image20Regular />, onClick: c.insertPicture };
  const table: Command = { id: 'table', group: 'insert', label: 'Table', icon: <Table20Regular />, onClick: c.insertTable };
  // 365 has no Emoji button on the Insert tab; it sits with the text formatting (Format text).
  const emoji: Command = { id: 'emoji', group: 'clear', label: 'Emoji', icon: <Emoji20Regular />, onClick: c.insertEmoji };
  // 365's "Table options" (shown with the cursor in a table): Insert above/below/left/right, Delete rows/columns/table.
  const tableOptions: Command = {
    id: 'table-options',
    group: 'table',
    label: 'Table options',
    icon: <TableSettings20Regular />,
    disabled: !c.inTable,
    menu: [
      { id: 'tb-above', label: 'Insert above', onClick: () => c.tableOp('insertAbove') },
      { id: 'tb-below', label: 'Insert below', onClick: () => c.tableOp('insertBelow') },
      { id: 'tb-left', label: 'Insert left', onClick: () => c.tableOp('insertLeft') },
      { id: 'tb-right', label: 'Insert right', onClick: () => c.tableOp('insertRight') },
      { id: 'tb-delrows', label: 'Delete rows', onClick: () => c.tableOp('deleteRows') },
      { id: 'tb-delcols', label: 'Delete columns', onClick: () => c.tableOp('deleteColumns') },
      { id: 'tb-deltable', label: 'Delete table', onClick: () => c.tableOp('deleteTable') },
    ],
  };
  const message: Command[] = [
    { id: 'undo', group: 'clipboard', label: 'Undo', icon: <ArrowUndo20Regular />, onClick: () => c.exec('undo'), iconOnly: true },
    paste,
    painter,
    fontName,
    fontSizeBasic,
    fmt('bold', <TextBold20Regular />, 'basic'),
    fmt('italic', <TextItalic20Regular />, 'basic'),
    fmt('underline', <TextUnderline20Regular />, 'basic'),
    fmt('bullets', <TextBulletListLtr20Regular />, 'basic'),
    fmt('numbering', <TextNumberListLtr20Regular />, 'basic'),
    attach,
    link,
    signature,
    {
      id: 'importance-high',
      group: 'tags',
      label: 'High importance',
      icon: <Important20Regular />,
      pressed: c.importance === 'high',
      onClick: () => c.setImportance(c.importance === 'high' ? 'normal' : 'high'),
    },
  ];
  const insert: Command[] = [attach, link, signature, pictures, table, tableOptions];
  // Options (Outlook's Options tab): importance, sensitivity, tracking (receipts) and delay delivery. Encrypt is not
  // offered (exmail has no message encryption).
  const sens: { v: Sensitivity; label: string }[] = [
    { v: 'normal', label: 'Normal' },
    { v: 'personal', label: 'Personal' },
    { v: 'private', label: 'Private' },
    { v: 'confidential', label: 'Confidential' },
  ];
  const options: Command[] = [
    { id: 'opt-high', group: 'importance', label: 'High importance', icon: <Important20Regular />, pressed: c.importance === 'high', onClick: () => c.setImportance(c.importance === 'high' ? 'normal' : 'high') },
    { id: 'opt-low', group: 'importance', label: 'Low importance', icon: <ArrowDown20Regular />, pressed: c.importance === 'low', onClick: () => c.setImportance(c.importance === 'low' ? 'normal' : 'low') },
    {
      id: 'sensitivity',
      group: 'sensitivity',
      label: c.sensitivity === 'normal' ? 'Sensitivity' : `Sensitivity: ${sens.find((x) => x.v === c.sensitivity)?.label ?? ''}`,
      icon: <LockClosed20Regular />,
      large: true,
      menu: sens.map((x) => ({ id: `sens-${x.v}`, label: x.label, checked: c.sensitivity === x.v, onClick: () => c.setSensitivity(x.v) })),
    },
    { id: 'delivery-receipt', group: 'tracking', label: 'Request a delivery receipt', icon: <MailCheckmark20Regular />, pressed: c.deliveryReceipt, onClick: () => c.setDeliveryReceipt(!c.deliveryReceipt) },
    { id: 'read-receipt', group: 'tracking', label: 'Request a read receipt', icon: <Eye20Regular />, pressed: c.readReceipt, onClick: () => c.setReadReceipt(!c.readReceipt) },
    { id: 'schedule', group: 'delay', label: c.scheduledAt ? 'Change scheduled time' : 'Schedule send', icon: <CalendarClock20Regular />, large: true, pressed: !!c.scheduledAt, onClick: c.schedule },
    showFrom,
    ...(c.scheduledAt ? [{ id: 'unschedule', group: 'delay', label: 'Cancel schedule', icon: <Dismiss20Regular />, onClick: c.cancelSchedule }] : []),
  ];
  const format: Command[] = [
    { id: 'undo', group: 'clipboard', label: 'Undo', icon: <ArrowUndo20Regular />, onClick: () => c.exec('undo'), iconOnly: true },
    { id: 'redo', group: 'clipboard', label: 'Redo', icon: <ArrowRedo20Regular />, onClick: () => c.exec('redo'), iconOnly: true },
    fontSize,
    fmt('bold', <TextBold20Regular />, 'font'),
    fmt('italic', <TextItalic20Regular />, 'font'),
    fmt('underline', <TextUnderline20Regular />, 'font'),
    fmt('strikethrough', <TextStrikethrough20Regular />, 'font'),
    fontColor,
    highlight,
    fmt('bullets', <TextBulletListLtr20Regular />, 'paragraph'),
    fmt('numbering', <TextNumberListLtr20Regular />, 'paragraph'),
    fmt('outdent', <TextIndentDecreaseLtr20Regular />, 'paragraph'),
    fmt('indent', <TextIndentIncreaseLtr20Regular />, 'paragraph'),
    align,
    link,
    fmt('clearFormatting', <TextClearFormatting20Regular />, 'clear'),
    emoji,
  ];
  // "..." of the Message tab: the importance (Outlook's Tags group).
  const importance: MenuEntry[] = [
    { id: 'imp-high', label: 'High importance', icon: <Important20Regular />, checked: c.importance === 'high', onClick: () => c.setImportance(c.importance === 'high' ? 'normal' : 'high') },
    { id: 'imp-low', label: 'Low importance', icon: <ArrowDown20Regular />, checked: c.importance === 'low', onClick: () => c.setImportance(c.importance === 'low' ? 'normal' : 'low') },
    { id: 'more-delivery-receipt', label: 'Request a delivery receipt', icon: <MailCheckmark20Regular />, checked: c.deliveryReceipt, onClick: () => c.setDeliveryReceipt(!c.deliveryReceipt) },
    { id: 'more-read-receipt', label: 'Request a read receipt', icon: <Eye20Regular />, checked: c.readReceipt, onClick: () => c.setReadReceipt(!c.readReceipt) },
    { id: 'more-from', label: 'Show From', icon: <PersonMail20Regular />, checked: c.showFrom, onClick: () => c.setShowFrom(!c.showFrom) },
    { id: 'more-schedule', label: 'Schedule send', icon: <CalendarClock20Regular />, onClick: c.schedule },
  ];
  return { message, insert, format, options, importance };
}

export function MailRibbon({
  navOpen,
  onToggleNav,
  message,
  selection,
  moveTargets,
  onCreateFolder,
  onClassify,
  onDelete,
  onMove,
  onToggleRead,
  onToggleFlag,
  onComplete,
  onClearFlag,
  onTogglePin,
  onArchive,
  inArchive,
  onNewMail,
  onNewEvent,
  onAnswer,
  compose,
  composeOnly,
  onJunk,
  inJunk,
  categorize,
  layout,
  onShortcuts,
  extras,
  onIgnore,
  onPrint,
  onMeeting,
  undo,
  onSettings,
  viewOptions,
}: MailRibbonProps) {
  const styles = useStyles();
  const classic = useLocalPrefs().ribbon === 'classic';
  const settingsCtx = useSettings();
  const [tab, setTab] = useState<RibbonTab>(composeOnly ? 'message' : 'home');
  const [pickFolder, setPickFolder] = useState(false);
  // A compose form opening selects Message; closing it goes back to Home.
  const composing = !!compose;
  useEffect(() => {
    if (composing) setTab('message');
    else if (!composeOnly) setTab((t) => (t === 'message' || t === 'insert' || t === 'format' || t === 'options' ? 'home' : t));
  }, [composing, composeOnly]);
  const sel = selection ?? (message ? [message] : []);
  const ids = sel.map((x) => x.id);
  const none = sel.length === 0;
  // Answers need exactly one message open.
  const m = sel.length === 1 ? message : undefined;
  const anyUnread = sel.some((x) => !x.isRead);
  const anyUnflagged = sel.some((x) => x.flag.flagStatus !== 'flagged');
  const anyUnpinned = sel.some((x) => x.isPinned !== true);
  const auto = extras?.automation;

  const home: Command[] = [
    { id: 'delete', iconOnly: true, group: 'delete', label: 'Delete', icon: <Delete20Regular />, disabled: none, onClick: () => !none && onDelete(ids) },
    { id: 'archive', iconOnly: true, group: 'delete', label: 'Archive', icon: <Archive20Regular />, disabled: none || !onArchive || inArchive, onClick: () => !none && onArchive?.(ids) },
    { id: 'ignore', iconOnly: true, group: 'delete', label: 'Ignore', icon: <DismissCircle20Regular />, disabled: none || !onIgnore || sel.some((x) => x.isDraft), onClick: () => !none && onIgnore?.(sel, true) },
    ...(auto ? [{ id: 'sweep', iconOnly: true, group: 'delete', label: 'Sweep', icon: <Broom20Regular />, disabled: !m || !m.from?.emailAddress.address, onClick: () => m && auto.sweep(m) }] : []),
    {
      id: 'junk', iconOnly: true,
      group: 'report',
      label: inJunk ? 'Not junk' : 'Report junk',
      icon: inJunk ? <ShieldCheckmark20Regular /> : <ShieldError20Regular />,
      disabled: none || !onJunk || sel.some((x) => x.isDraft),
      onClick: () => !none && onJunk?.(ids, !inJunk),
    },
    ...(inJunk
      ? []
      : [
          // 365 sends a phishing report to Microsoft's service; exmail has none: it is Exchange's MarkAsJunk.
          { id: 'phishing', iconOnly: true, group: 'report', label: 'Report phishing', icon: <ShieldError20Filled />, disabled: none || !onJunk || sel.some((x) => x.isDraft), onClick: () => !none && onJunk?.(ids, true) },
        ]),
    {
      id: 'block', iconOnly: true,
      group: 'report',
      label: 'Block',
      icon: <PersonProhibited20Regular />,
      disabled: none || !extras || sel.some((x) => x.isDraft),
      menu: none || !extras ? [] : [
        { id: 'block-sender', label: 'Block sender', onClick: () => extras.onBlock(sel, true) },
        { id: 'block-never', label: 'Never block sender', onClick: () => extras.onBlock(sel, false) },
      ],
    },
    { id: 'reply', iconOnly: true, group: 'respond', label: 'Reply', icon: <ArrowReply20Regular />, disabled: !m || !onAnswer, onClick: () => m && onAnswer?.(m, 'reply') },
    { id: 'replyall', iconOnly: true, group: 'respond', label: 'Reply all', icon: <ArrowReplyAll20Regular />, disabled: !m || !onAnswer, onClick: () => m && onAnswer?.(m, 'replyAll') },
    { id: 'forward', iconOnly: true, group: 'respond', label: 'Forward', icon: <ArrowForward20Regular />, disabled: !m || !onAnswer, onClick: () => m && onAnswer?.(m, 'forward') },
    { id: 'meeting', iconOnly: true, group: 'respond', label: 'Meeting', icon: <CalendarAdd20Regular />, disabled: !m || !onMeeting, onClick: () => m && onMeeting?.(m) },
    {
      id: 'move', iconOnly: true,
      group: 'move',
      label: 'Move to',
      icon: <FolderArrowRight20Regular />,
      blue: true,
      disabled: none,
      menu: none ? [] : moveTargets.filter((f) => !sel.every((x) => x.parentFolderId === f.id)).map((f) => ({ id: f.id, label: f.displayName, onClick: () => onMove(ids, f.id) })),
    },
    ...(auto
      ? [
          {
            id: 'quicksteps', iconOnly: true, group: 'quicksteps', label: 'Quick steps', icon: <FlashPlay20Regular />,
            menu: [
              ...auto.quickSteps.map((q) => ({ id: `qs-${q.id}`, label: q.name, disabled: none, onClick: () => auto.runQuickStep(q, sel) })),
              { id: 'qs-new', label: 'New quick step', onClick: auto.newQuickStep },
              { id: 'qs-manage', label: 'Manage quick steps', onClick: auto.manageQuickSteps },
            ],
          },
        ]
      : []),
    {
      id: 'read',
      group: 'tags',
      label: !none && anyUnread ? 'Mark as read' : 'Mark as unread',
      icon: !none && anyUnread ? <MailRead20Regular /> : <MailUnread20Regular />,
      disabled: none,
      onClick: () => !none && onToggleRead(sel),
    },
    { id: 'flag', iconOnly: true, group: 'tags', label: none || anyUnflagged ? 'Flag' : 'Unflag', icon: none || anyUnflagged ? <Flag20Regular /> : <Flag20Filled />, disabled: none, onClick: () => !none && onToggleFlag(sel) },
    // 365's split button: "Expand to see flag options" = Today, Tomorrow, This week, Next week, No date, Set date, Mark complete,
    // Clear flag (automation/FlagMenu.tsx).
    ...(auto && onComplete
      ? [{ id: 'flagoptions', iconOnly: true, group: 'tags', label: 'Expand to see flag options', icon: <ChevronDown16Regular />, disabled: none, menu: none ? [] : flagEntries(sel, { automation: auto, onComplete: (ms, complete) => (complete ? onComplete(ms) : onClearFlag?.(ms)) }) }]
      : []),
    ...(categorize ? [{ id: 'categorize', iconOnly: true, group: 'tags', label: 'Categorize', icon: <TagMultiple20Regular />, disabled: none, menu: none ? [] : categorize }] : []),
    ...(onTogglePin ? [{ id: 'pin', iconOnly: true, group: 'tags', label: !none && !anyUnpinned ? 'Unpin' : 'Pin', icon: !none && !anyUnpinned ? <PinOff20Regular /> : <Pin20Regular />, disabled: none, onClick: () => !none && onTogglePin(sel) }] : []),
    {
      id: 'rules', iconOnly: true,
      group: 'tags',
      label: 'Rules',
      icon: <FolderMail20Regular />,
      disabled: !extras || !m,
      menu: !extras || !m ? [] : [
        { id: 'rule-create', label: 'Create rule', onClick: () => (auto && m ? auto.createRuleFrom(m) : extras.onCreateRule()) },
      ],
    },
    { id: 'print', iconOnly: true, group: 'print', label: 'Print', icon: <Print20Regular />, disabled: !m || !onPrint, onClick: () => m && onPrint?.(m) },
    { id: 'undo', iconOnly: true, group: 'undo', label: undo?.label ? `Undo ${undo.label}` : 'Undo', icon: <ArrowUndo20Regular />, disabled: !undo?.label, onClick: undo?.run },
  ];
  const view: Command[] = [
    { id: 'viewsettings', group: 'settings', label: 'View settings', icon: <Settings20Regular />, disabled: !onSettings, onClick: onSettings, blue: true },
    {
      id: 'messages',
      group: 'messages',
      label: 'Messages',
      icon: <ChatMultiple20Regular />,
      disabled: !layout,
      menu: layout
        ? [
            { id: 'conv-on', label: 'Show email grouped by conversation', checked: layout.conversationView, onClick: () => layout.onConversationView(true) },
            { id: 'conv-off', label: 'Show email as individual messages', checked: !layout.conversationView, onClick: () => layout.onConversationView(false) },
          ]
        : [],
    },
    {
      id: 'zoom',
      group: 'messages',
      label: 'Zoom',
      icon: <ZoomIn20Regular />,
      disabled: !viewOptions,
      menu: viewOptions
        ? [
            { id: 'zoom-in', label: 'Zoom in', icon: <ZoomIn20Regular />, onClick: () => viewOptions.onZoom(stepZoom(viewOptions.zoom, 1)) },
            { id: 'zoom-out', label: 'Zoom out', icon: <ZoomOut20Regular />, onClick: () => viewOptions.onZoom(stepZoom(viewOptions.zoom, -1)) },
            ...ZOOM_STEPS.map((z) => ({ id: `zoom-${z}`, label: `${z}%`, checked: viewOptions.zoom === z, onClick: () => viewOptions.onZoom(z) })),
          ]
        : [],
    },
    {
      id: 'ribbon',
      group: 'layout',
      label: 'Ribbon',
      icon: <Board20Regular />,
      menu: [
        { id: 'ribbon-classic', label: 'Classic ribbon', checked: classic, onClick: () => saveLocalPrefs({ ribbon: 'classic' }) },
        { id: 'ribbon-simplified', label: 'Simplified ribbon', checked: !classic, onClick: () => saveLocalPrefs({ ribbon: 'simplified' }) },
      ],
    },
    {
      id: 'folderpane',
      group: 'layout',
      label: 'Folder pane',
      icon: <PanelLeft20Regular />,
      menu: [
        { id: 'folderpane-show', label: 'Show navigation pane', checked: navOpen, onClick: () => !navOpen && onToggleNav() },
        { id: 'folderpane-hide', label: 'Hide navigation pane', checked: !navOpen, onClick: () => navOpen && onToggleNav() },
      ],
    },
    {
      id: 'layout',
      group: 'layout',
      label: 'Layout',
      icon: <Board20Regular />,
      disabled: !layout,
      menu: layout
        ? [
            { id: 'pane-right', label: 'Show reading pane on the right', checked: layout.readingPane === 'right', onClick: () => layout.onReadingPane('right') },
            { id: 'pane-bottom', label: 'Show reading pane on the bottom', checked: layout.readingPane === 'bottom', onClick: () => layout.onReadingPane('bottom') },
            { id: 'pane-off', label: 'Hide reading pane', checked: layout.readingPane === 'off', onClick: () => layout.onReadingPane('off') },
          ]
        : [],
    },
    {
      id: 'preview',
      group: 'layout',
      label: 'Message preview',
      icon: <TextDensity20Regular />,
      disabled: !viewOptions?.onPreview,
      menu: viewOptions?.onPreview
        ? [
            { id: 'preview-show', label: 'Show preview text', checked: viewOptions.preview !== false, onClick: () => viewOptions.onPreview?.(true) },
            { id: 'preview-hide', label: 'Hide preview text', checked: viewOptions.preview === false, onClick: () => viewOptions.onPreview?.(false) },
          ]
        : [],
    },
    {
      id: 'density',
      group: 'layout',
      label: 'Density',
      icon: <TextDensity20Regular />,
      disabled: !viewOptions,
      menu: viewOptions
        ? (['roomy', 'cozy', 'compact'] as const).map((d) => ({ id: `density-${d}`, label: d[0].toUpperCase() + d.slice(1), checked: viewOptions.density === d, onClick: () => viewOptions.onDensity(d) }))
        : [],
    },
  ];
  const help: Command[] = [
    { id: 'help', group: 'help', label: 'Help', icon: <QuestionCircle20Regular />, disabled: !onShortcuts, onClick: onShortcuts },
    { id: 'shortcuts', group: 'help', label: 'Keyboard shortcuts', icon: <Keyboard20Regular />, disabled: !onShortcuts, onClick: onShortcuts },
  ];

  const c = compose ? composeCommands(compose, styles.swatch) : null;
  const tabs: { value: RibbonTab; label: string }[] = [
    ...(composeOnly ? [] : ([{ value: 'home', label: 'Home' }, { value: 'view', label: 'View' }, { value: 'help', label: 'Help' }] as const)),
    ...(c ? ([{ value: 'message', label: 'Message' }, { value: 'insert', label: 'Insert' }, { value: 'format', label: 'Format text' }, { value: 'options', label: 'Options' }] as const) : []),
  ];
  const shown: RibbonTab = tabs.some((t) => t.value === tab) ? tab : (tabs[0]?.value ?? 'home');
  const rows: Record<RibbonTab, Command[]> = {
    home,
    view,
    help,
    message: c?.message ?? [],
    insert: c?.insert ?? [],
    format: c?.format ?? [],
    options: c?.options ?? [],
  };
  const label = tabs.find((t) => t.value === shown)?.label ?? 'Home';

  const switcher = <LayoutSwitcher classic={classic} />;
  // 365's New menu: Mail, Mail from template, Event, Group, Newsletter, Document, Spreadsheet, Presentation. Templates, Microsoft 365
  // groups, newsletters and Office documents are cloud-only; Mail and Event remain.
  const newMenu = (
    <MenuEntries
      entries={[
        { id: 'new-mail', label: 'Mail', icon: <Compose20Regular />, disabled: !onNewMail, onClick: () => onNewMail?.() },
        { id: 'new-event', label: 'Event', icon: <CalendarAdd20Regular />, disabled: !onNewEvent, onClick: () => onNewEvent?.() },
      ]}
    />
  );

  const find = (id: string) => rows[shown].find((x) => x.id === id);
  const home_ = (id: string) => home.find((x) => x.id === id);
  const quickSteps = auto ? (
    <QuickStepGallery
      steps={auto.quickSteps.map((q) => ({ id: q.id, name: q.name }))}
      disabled={none}
      onRun={(id) => {
        const q = auto.quickSteps.find((x) => x.id === id);
        if (q) auto.runQuickStep(q, sel);
      }}
      more={[
        { id: 'qs-new', label: 'Create new quick step', onClick: auto.newQuickStep },
        { id: 'qs-manage', label: 'Manage quick steps', onClick: auto.manageQuickSteps },
      ]}
    />
  ) : undefined;
  const quickStepsSimple = auto ? (
    <QuickStepGallery
      simple
      steps={auto.quickSteps.map((q) => ({ id: q.id, name: q.name }))}
      disabled={none}
      onRun={(id) => {
        const q = auto.quickSteps.find((x) => x.id === id);
        if (q) auto.runQuickStep(q, sel);
      }}
      more={[
        { id: 'qs-new', label: 'Create new quick step', onClick: auto.newQuickStep },
        { id: 'qs-manage', label: 'Manage quick steps', onClick: auto.manageQuickSteps },
      ]}
    />
  ) : undefined;
  const parts: HomeParts = {
    find: home_,
    moveMenu: <MoveMenu folders={moveTargets} sel={sel} onMove={onMove} onCreate={onCreateFolder} onClassify={onClassify} onPick={() => setPickFolder(true)} />,
    blockMenu: home_('block')?.menu ?? [],
    flagMenu: home_('flagoptions')?.menu ?? [],
    deleteMenu: [
      { id: 'del-delete', label: 'Delete', disabled: none, onClick: () => !none && onDelete(ids) },
      { id: 'del-ignore', label: 'Ignore', disabled: home_('ignore')?.disabled, onClick: () => home_('ignore')?.onClick?.() },
    ],
    rulesMenu: [],
    categorizeMenu: [],
    newMenu: newMenu,
    newMail: onNewMail,
    quickSteps,
    quickStepsSimple,
    none,
    inJunk: !!inJunk,
    anyUnflagged,
  };
  const classicGroups: CGroup[] =
    shown === 'home' ? homeGroups(parts) : shown === 'view' ? viewGroups(find) : shown === 'help' ? helpGroups(find) : composeClassic(shown, find, compose ?? null);
  const simpleItems: CItem[] | null = shown === 'home' ? homeSimple(parts) : shown === 'view' ? viewSimple(find) : shown === 'help' ? helpSimple(find) : null;

  return (
    <div className={styles.root} role="region" aria-label="Ribbon" style={{ height: classic ? '136px' : '76px' }}>
      <div className={styles.row1}>
        {!composeOnly && (
          <>
            <Tooltip content={navOpen ? 'Hide navigation pane' : 'Show navigation pane'} relationship="label">
              <Button appearance="subtle" className={styles.hamburger} icon={<Navigation20Regular />} onClick={onToggleNav} aria-expanded={navOpen}>
                <span style={{ position: 'absolute', width: 0, height: 0, overflow: 'hidden' }}>{navOpen ? 'Hide navigation pane' : 'Show navigation pane'}</span>
              </Button>
            </Tooltip>
            <Menu positioning="below-start" hasIcons>
              <MenuTrigger disableButtonEnhancement>
                <Button appearance="subtle" className={styles.file} aria-haspopup="menu">
                  File
                </Button>
              </MenuTrigger>
              <MenuPopover>
                <MenuList>
                  {/* 365's File menu starts with Account info: Settings > Account > Email account. */}
                  <MenuItem disabled={!settingsCtx} onClick={() => settingsCtx?.open('account/accounts')}>
                    Account info
                  </MenuItem>
                  <Menu hasIcons>
                    <MenuTrigger disableButtonEnhancement>
                      <MenuItem disabled={!m || !extras}>Download</MenuItem>
                    </MenuTrigger>
                    <MenuPopover>
                      <MenuList>
                        <MenuItem onClick={() => m && extras?.onDownload(m)}>Download as EML</MenuItem>
                        <MenuItem onClick={() => m && extras?.onDownload(m, 'msg')}>Download as MSG</MenuItem>
                      </MenuList>
                    </MenuPopover>
                  </Menu>
                  <MenuItem disabled={!m || !onPrint} onClick={() => m && onPrint?.(m)}>
                    Print
                  </MenuItem>
                  <MenuItem disabled={!onSettings} onClick={onSettings}>
                    Settings
                  </MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
          </>
        )}
        <TabList className={styles.tabs} size="small" aria-label="Ribbon tabs" selectedValue={shown} onTabSelect={(_, d) => setTab(d.value as RibbonTab)}>
          {tabs.map((t) => (
            <Tab key={t.value} className={styles.tab} value={t.value}>
              {t.label}
            </Tab>
          ))}
        </TabList>
      </div>
      <div className={styles.row2} style={classic ? { marginTop: '5px', height: '100px', alignItems: 'flex-start', paddingLeft: '4px' } : undefined}>
        {classic ? (
          <ClassicRow key={shown} groups={classicGroups} label={label} />
        ) : (
          simpleItems ? <SimpleRow key={shown} items={simpleItems} label={label} /> : <CommandRow key={shown} commands={rows[shown]} label={label} extra={shown === 'message' ? c?.importance : undefined} />
        )}
        <Toolbar aria-label="Ribbon layout" style={{ padding: 0, flexShrink: 0, alignSelf: classic ? 'flex-end' : undefined }}>
          {switcher}
        </Toolbar>
      </div>
      <RibbonKeytips />
      <MoveDialog open={pickFolder} folders={moveTargets} sel={sel} onMove={onMove} onClose={() => setPickFolder(false)} />
    </div>
  );
}

