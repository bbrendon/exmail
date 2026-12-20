// The Classic layout of Mail's Home, View and Help tabs as live 365 has them (capture 2026-12-19, tests/snap
// ribbon-classic-*): which commands there are, their order, which are large, small or split, and the names. The behaviour
// (handlers, enabled state, menus) comes from the `Command`s MailRibbon builds for the Simplified layout; this file
// only arranges them. Cloud-only commands (Share to Teams, Snooze, Policy, More apps, Viva Insights, Discover groups,
// Immersive reader, Sync, My day, Chat with Copilot) are not drawn.

import {
  Archive32Regular,
  ArrowForward32Regular,
  ArrowReply32Regular,
  ArrowReplyAll32Regular,
  ArrowUndo32Regular,
  Board32Regular,
  Broom32Regular,
  CalendarLtr32Regular,
  ChatMultiple32Regular,
  Compose32Regular,
  Delete32Regular,
  DismissCircle16Regular,
  Flag32Regular,
  FolderArrowRight32Regular,
  FolderMail32Regular,
  MailRead32Regular,
  PanelLeft32Regular,
  PersonProhibited16Regular,
  Pin32Regular,
  Print32Regular,
  QuestionCircle32Regular,
  Settings32Regular,
  ShieldError32Filled,
  ShieldError32Regular,
  TagMultiple24Regular,
  TextDensity32Regular,
  ZoomIn32Regular,
} from '@fluentui/react-icons';
import {
  Archive20Regular,
  ArrowForward20Regular,
  ArrowReply20Regular,
  ArrowReplyAll20Regular,
  ArrowUndo20Regular,
  Broom20Regular,
  CalendarAdd20Regular,
  ChatMultiple20Regular,
  Compose20Regular,
  Delete20Regular,
  DismissCircle20Regular,
  Flag20Regular,
  FolderArrowRight20Regular,
  FolderMail20Regular,
  MailRead20Regular,
  PanelLeft20Regular,
  PersonProhibited20Regular,
  Pin20Regular,
  Print20Regular,
  QuestionCircle20Regular,
  Settings20Regular,
  ShieldError20Filled,
  ShieldError20Regular,
  TagMultiple20Regular,
  TextDensity20Regular,
  ZoomIn20Regular,
  Board20Regular,
} from '@fluentui/react-icons';
import type { ReactElement, ReactNode } from 'react';
import { ComboBox, type CGroup, type CItem } from './ClassicRibbon';
import { CASE_LABELS, type CaseKind } from './compose/textcase';
import { BLOCK_STYLES } from './compose/editor';
import { COMMANDS, FONT_COLORS, FONT_NAMES, FONT_SIZES, HIGHLIGHT_COLORS, type EditorCommand } from './compose/editor';
import type { Sensitivity } from '../api/types';
import {
  ArrowDown16Regular,
  ArrowRedo16Regular,
  ArrowUndo16Regular,
  Attach16Regular,
  Attach32Regular,
  CalendarClock32Regular,
  ClipboardPaste32Regular,
  Copy16Regular,
  Cut16Regular,
  Dismiss32Regular,
  Emoji16Regular,
  Highlight16Regular,
  Image16Regular,
  Image32Regular,
  Important16Regular,
  Link16Regular,
  Link32Regular,
  LockClosed16Regular,
  LockClosed32Regular,
  PaintBrush16Regular,
  TextCaseTitle16Regular,
  TextHeader1Lines16Regular,
  TextQuote16Regular,
  TextLineSpacing16Regular,
  TextParagraphDirectionLeft16Regular,
  TextParagraphDirectionRight16Regular,
  Accessibility32Regular,
  ArrowDownload32Regular,
  MoreHorizontal32Regular,
  Save32Regular,
  TextT32Regular,
  Document32Regular,
  Signature16Regular,
  Signature32Regular,
  Table16Regular,
  Table32Regular,
  TextBold16Regular,
  TextBulletListLtr16Regular,
  TextEditStyleCharacterA32Regular,
  TextClearFormatting16Regular,
  TextColor16Regular,
  TextIndentDecreaseLtr16Regular,
  TextIndentIncreaseLtr16Regular,
  TextItalic16Regular,
  TextNumberListLtr16Regular,
  TextStrikethrough16Regular,
  TextSubscript16Regular,
  TextSuperscript16Regular,
  TextUnderline16Regular,
  TextAlignLeft16Regular,
} from '@fluentui/react-icons';
import type { Command, MenuEntry } from './MailRibbon';

type Find = (id: string) => Command | undefined;

/** A `CItem` that takes behaviour from a Simplified command. */
function from(find: Find, id: string, over: Omit<CItem, 'id' | 'onClick' | 'disabled' | 'pressed'> & { menuFrom?: boolean }): CItem {
  const c = find(id);
  const { menuFrom, ...rest } = over;
  return { id, onClick: c?.onClick, disabled: c ? c.disabled : true, pressed: c?.pressed, ...rest, menu: menuFrom ? c?.menu : rest.menu, split: rest.split && { ...rest.split, menu: rest.split.menu } };
}

export interface HomeParts {
  find: Find;
  /** The Move menu (365's folder list), the Quick steps menus, the Flag menu, Block menu. */
  moveMenu: ReactNode | MenuEntry[];
  blockMenu: MenuEntry[];
  flagMenu: MenuEntry[];
  rulesMenu: MenuEntry[];
  categorizeMenu: MenuEntry[];
  newMenu: ReactNode;
  newMail?: () => void;
  /** The quick steps gallery (ClassicRibbon.tsx QuickStepGallery), none without the automation layer. */
  quickSteps?: ReactElement;
  quickStepsSimple?: ReactElement;
  /** The entries of the Delete split's menu (Simplified). */
  deleteMenu: MenuEntry[];
  none: boolean;
  /** The folder shown is Junk Email. */
  inJunk: boolean;
  anyUnflagged: boolean;
}

export function homeGroups(p: HomeParts): CGroup[] {
  const { find } = p;
  const junk = from(find, 'junk', { name: p.inJunk ? 'Not junk' : 'Report junk', icon: <ShieldError32Regular />, size: 'large' });
  const groups: CGroup[] = [
    {
      id: 'new',
      label: 'New',
      cols: [{ id: 'new', name: 'New', icon: <Compose32Regular />, size: 'large', blue: true, tip: 'Create a new email message', onClick: p.newMail, disabled: !p.newMail, split: { name: 'Expand to see more New options', menu: p.newMenu, minWidth: 174 } }],
    },
    {
      id: 'delete',
      label: 'Delete',
      cols: [
        [
          from(find, 'ignore', { name: 'Ignore', icon: <DismissCircle16Regular />, size: 'small', ghost: true }),
          { ...from(find, 'block', { name: 'Block', icon: <PersonProhibited16Regular />, size: 'small', ghost: true }), menu: undefined, onClick: undefined, disabled: find('block')?.disabled, split: { name: 'Expand to see more block options', menu: p.blockMenu } },
        ],
        from(find, 'delete', { name: 'Delete', icon: <Delete32Regular />, size: 'large' }),
        from(find, 'archive', { name: 'Archive', icon: <Archive32Regular />, size: 'large' }),
      ],
    },
    {
      id: 'report',
      label: 'Report',
      cols: [junk, ...(p.inJunk ? [] : [from(find, 'phishing', { name: 'Report phishing', icon: <ShieldError32Filled />, size: 'large' })])],
    },
    {
      id: 'respond',
      label: 'Respond',
      cols: [
        from(find, 'reply', { name: 'Reply', icon: <ArrowReply32Regular />, size: 'large' }),
        from(find, 'replyall', { name: 'Reply all', icon: <ArrowReplyAll32Regular />, size: 'large' }),
        from(find, 'forward', { name: 'Forward', icon: <ArrowForward32Regular />, size: 'large', split: { name: 'Expand to see forward options', menu: [{ id: 'fwd', label: 'Forward', onClick: () => find('forward')?.onClick?.() }], disabled: find('forward')?.disabled } }),
        from(find, 'meeting', { name: 'Meeting', icon: <CalendarLtr32Regular />, size: 'large' }),
      ],
    },
    {
      id: 'move',
      label: 'Move',
      cols: [
        ...(find('sweep') ? [from(find, 'sweep', { name: 'Sweep', icon: <Broom32Regular />, size: 'large' })] : []),
        { ...from(find, 'move', { name: 'Move', icon: <FolderArrowRight32Regular />, size: 'large', blue: true }), menu: p.moveMenu, disabled: find('move')?.disabled },
        from(find, 'rules', { name: 'Rules', icon: <FolderMail32Regular />, size: 'large', menuFrom: true }),
      ],
    },
  ];
  if (p.quickSteps) groups.push({ id: 'quicksteps', label: 'Quick steps', cols: [{ id: 'quicksteps', name: 'Quick steps', icon: <span />, size: 'large', custom: p.quickSteps }] });
  groups.push(
    {
      id: 'tags',
      label: 'Tags',
      cols: [
        from(find, 'read', { name: 'Read / Unread', icon: <MailRead32Regular />, size: 'large' }),
        from(find, 'categorize', { name: 'Categorize', icon: <TagMultiple24Regular />, size: 'large', menuFrom: true }),
        from(find, 'flag', { name: 'Flag', icon: <Flag32Regular />, size: 'large', split: { name: 'Expand to see flag options', menu: p.flagMenu, disabled: p.none } }),
        ...(find('pin') ? [from(find, 'pin', { name: 'Pin', icon: <Pin32Regular />, size: 'large' })] : []),
      ],
    },
    { id: 'print', label: 'Print', cols: [from(find, 'print', { name: 'Print', icon: <Print32Regular />, size: 'large' })] },
    { id: 'undo', label: 'Undo', cols: [from(find, 'undo', { name: 'Undo', icon: <ArrowUndo32Regular />, size: 'large' })] },
  );
  return groups;
}

export function viewGroups(find: Find): CGroup[] {
  const m = (id: string, over: Omit<CItem, 'id' | 'onClick' | 'disabled' | 'pressed'>) => from(find, id, { menuFrom: true, ...over });
  return [
    { id: 'settings', label: 'Current view', cols: [from(find, 'viewsettings', { name: 'View settings', icon: <Settings32Regular />, size: 'large', blue: true })] },
    {
      id: 'messages',
      label: 'Messages',
      cols: [
        m('messages', { name: 'Conversations', icon: <ChatMultiple32Regular />, size: 'large' }),
        m('preview', { name: 'Message preview', icon: <TextDensity32Regular />, size: 'large' }),
        from(find, 'zoom', { name: 'Zoom', icon: <ZoomIn32Regular />, size: 'large', menuFrom: true, noChevron: true }),
      ],
    },
    {
      id: 'layout',
      label: 'Layout',
      cols: [
        m('ribbon', { name: 'Ribbon', icon: <Board32Regular />, size: 'large' }),
        m('folderpane', { name: 'Folder pane', icon: <PanelLeft32Regular />, size: 'large' }),
        m('layout', { name: 'Reading pane', icon: <Board32Regular />, size: 'large' }),
        m('density', { name: 'Density', icon: <TextDensity32Regular />, size: 'large' }),
      ],
    },
  ];
}

// 365's Classic Help tab (live capture ribbon-classic-help): Help, Tips, Feedback, Get Diagnostics; no "Keyboard shortcuts" button
// (the shortcuts stay on "?" and in the Simplified ribbon's Help tab).
export function helpGroups(find: Find): CGroup[] {
  return [
    {
      id: 'help',
      label: 'Help',
      cols: [
        from(find, 'help', { name: 'Help', icon: <QuestionCircle32Regular />, size: 'large' }),
      ],
    },
  ];
}

type Compose = import('./compose/Compose').ComposeController;

/** The compose tabs' Classic layout (captures compose-ribbon-message / -insert / -format / -options): small icon buttons in
 *  rows for the text commands, large ones for Insert and Options. Commands Exchange has no counterpart of (Copilot, Editor,
 *  Loop, Polls, Record, Apps, Viva Insights, Dictate, Quick Parts, Encrypt...) are not drawn. */
export function composeClassic(tab: string, _find: Find, c: Compose | null): CGroup[] {
  if (!c) return [];
  // 365 enables the text commands once the body has had the focus (and not in plain text).
  const dis = !c.bodyActive;
  const s = (id: string, name: string, icon: ReactElement, over: Partial<CItem> = {}): CItem => ({ id, name, icon, size: 'small', iconOnly: true, ghost: true, disabled: dis, ...over });
  const fmt = (cmd: EditorCommand, icon: ReactElement, over: Partial<CItem> = {}) => s(cmd, COMMANDS[cmd].label, icon, { pressed: COMMANDS[cmd].toggle ? !!c.states[cmd] : false, onClick: () => c.exec(cmd), ...over });
  const labeled = tab === 'format';
  const lab = (it: CItem): CItem => (labeled ? { ...it, iconOnly: false } : it);
  const swatch = (which: 'font' | 'highlight') =>
    (which === 'font' ? FONT_COLORS : HIGHLIGHT_COLORS).map((x) => ({
      id: `${which}:${x.name}`,
      label: x.name,
      icon: <span style={{ display: 'inline-block', width: 16, height: 16, borderRadius: 2, border: '1px solid #8886', boxSizing: 'border-box', background: x.color === 'inherit' ? 'linear-gradient(135deg, #000 50%, #fff 50%)' : x.color }} />,
      onClick: () => c.color(which, x.color),
    }));
  const exec = (cmd: string) => () => void document.execCommand(cmd);
  const paste: CItem = {
    id: 'paste',
    name: 'Paste',
    icon: <ClipboardPaste32Regular />,
    size: 'large',
    topHeight: 40,
    onClick: () => c.paste('formatted'),
    disabled: dis,
    split: {
      disabled: dis,
      name: 'Paste',
      menu: [
        { id: 'paste-formatted', label: 'Paste', onClick: () => c.paste('formatted') },
        { id: 'paste-text', label: 'Paste as plain text', onClick: () => c.paste('text') },
      ],
    },
  };
  const clipboard: CGroup = {
    id: 'clipboard',
    label: 'Clipboard',
    cols: [
      paste,
      {
        rows: [
          [lab(s('cut', 'Cut', <Cut16Regular />, { onClick: exec('cut') })), lab(s('copy', 'Copy', <Copy16Regular />, { onClick: exec('copy') })), lab(s('painter', 'Format painter', <PaintBrush16Regular />, { pressed: c.formatPainter, onClick: () => c.toggleFormatPainter(), onDoubleClick: () => c.toggleFormatPainter(true) }))],
          [lab(s('undo', 'Undo', <ArrowUndo16Regular />, { onClick: () => c.exec('undo') })), lab(s('redo', 'Redo', <ArrowRedo16Regular />, { onClick: () => c.exec('redo') }))],
        ],
      },
    ],
  };
  const fontBox = (name: string, value: string, width: number, entries: MenuEntry[], id: string): CItem => ({ id, name, icon: <span />, size: 'small', custom: <ComboBox name={name} value={value} width={width} entries={entries} disabled={dis} /> });
  const basic: CGroup = {
    id: 'basic',
    label: 'Basic text',
    cols: [
      {
        rows: [
          [
            fontBox('Font', 'Font', 102, FONT_NAMES.map((n) => ({ id: `font:${n}`, label: n, onClick: () => c.fontName(n) })), 'fontname'),
            fontBox('Font size', 'Font size', 38, FONT_SIZES.map((pt) => ({ id: `size:${pt}`, label: String(pt), onClick: () => c.fontSize(pt) })), 'fontsize'),
            s('changecase', 'Change case', <TextCaseTitle16Regular />, { ghost: false, noHid: true, menu: (['sentence', 'lower', 'upper', 'capitalize'] as CaseKind[]).map((k) => ({ id: `case:${k}`, label: CASE_LABELS[k], onClick: () => c.changeCase(k) })) }),
            fmt('clearFormatting', <TextClearFormatting16Regular />),
          ],
          [
            fmt('bold', <TextBold16Regular />),
            fmt('italic', <TextItalic16Regular />),
            fmt('underline', <TextUnderline16Regular />),
            fmt('strikethrough', <TextStrikethrough16Regular />, { noHid: true }),
            ...(tab === 'format' ? [fmt('subscript', <TextSubscript16Regular />, { ghost: false, noHid: true }), fmt('superscript', <TextSuperscript16Regular />, { ghost: false, noHid: true })] : []),
            s('highlight', 'Text highlight color', <Highlight16Regular />, { ghost: false, noHid: true, split: { name: 'Text highlight color', menu: swatch('highlight'), disabled: dis } }),
            s('fontcolor', 'Font color', <TextColor16Regular />, { ghost: false, noHid: true, split: { name: 'Font color', menu: swatch('font'), disabled: dis } }),
            ...(tab === 'message' ? [fmt('subscript', <TextSubscript16Regular />, { ghost: false, noHid: true }), fmt('superscript', <TextSuperscript16Regular />, { ghost: false, noHid: true })] : []),
          ],
          [
            fmt('bullets', <TextBulletListLtr16Regular />, { ghost: false }),
            fmt('numbering', <TextNumberListLtr16Regular />, { ghost: false }),
            fmt('outdent', <TextIndentDecreaseLtr16Regular />, { ghost: false, noHid: true, pressed: false }),
            fmt('indent', <TextIndentIncreaseLtr16Regular />, { ghost: false, noHid: true, pressed: false }),
            s('styles', 'Styles', <TextHeader1Lines16Regular />, { ghost: false, menu: BLOCK_STYLES.map((b) => ({ id: `style:${b.id}`, label: b.label, checked: c.block === b.id, onClick: () => c.setBlock(b.id) })) }),
            s('quote', 'Quote', <TextQuote16Regular />, { pressed: c.block === 'quote', onClick: c.toggleQuote }),
            s('align', 'Align', <TextAlignLeft16Regular />, { ghost: false, noHid: true, menu: (['alignLeft', 'alignCenter', 'alignRight', 'justify'] as const).map((a) => ({ id: a, label: COMMANDS[a].label, checked: !!c.states[a], onClick: () => c.exec(a) })) }),
            s('spacing', 'Spacing', <TextLineSpacing16Regular />, {
              ghost: false,
              noHid: true,
              menu: [
                { id: 'sp-single', label: 'Single', checked: c.spacing.line === 'single', onClick: () => c.setLineSpacing('single') },
                { id: 'sp-double', label: 'Double', checked: c.spacing.line === 'double', onClick: () => c.setLineSpacing('double') },
                { id: 'sp-before', label: c.spacing.before ? 'Remove space before paragraph' : 'Add space before paragraph', onClick: () => c.setParagraphSpace('before', !c.spacing.before) },
                { id: 'sp-after', label: c.spacing.after ? 'Remove space after paragraph' : 'Add space after paragraph', onClick: () => c.setParagraphSpace('after', !c.spacing.after) },
              ],
            }),
            // The Message tab has a menu (Left-to-right / Right-to-left), the Format tab one button that flips the direction.
            tab === 'format'
              ? s('direction', c.direction === 'rtl' ? 'Right-to-left' : 'Left-to-right', c.direction === 'rtl' ? <TextParagraphDirectionRight16Regular /> : <TextParagraphDirectionLeft16Regular />, { noHid: true, onClick: () => c.setDirection(c.direction === 'rtl' ? 'ltr' : 'rtl') })
              : s('direction', c.direction === 'rtl' ? 'Right-to-left' : 'Left-to-right', c.direction === 'rtl' ? <TextParagraphDirectionRight16Regular /> : <TextParagraphDirectionLeft16Regular />, {
                  ghost: false,
                  noHid: true,
                  menu: [
                    { id: 'dir-ltr', label: 'Left-to-right', checked: c.direction === 'ltr', onClick: () => c.setDirection('ltr') },
                    { id: 'dir-rtl', label: 'Right-to-left', checked: c.direction === 'rtl', onClick: () => c.setDirection('rtl') },
                  ],
                }),
          ],
        ],
      },
    ],
  };
  const attach: CItem = { id: 'attach', name: 'Attach file', icon: <Attach16Regular />, size: 'small', iconOnly: false, ghost: true, menu: [{ id: 'attach-computer', label: 'Browse this computer', onClick: c.attachFile }] };
  const link: CItem = { id: 'link', name: 'Link', icon: <Link16Regular />, size: 'small', iconOnly: false, ghost: true, disabled: dis, onClick: c.insertLink, split: { name: 'Link', disabled: dis, menu: [{ id: 'link-insert', label: 'Link', onClick: c.insertLink }] } };
  const signature: CItem = {
    id: 'signature',
    name: 'Signature',
    icon: <Signature16Regular />,
    size: 'small',
    iconOnly: false,
    ghost: true,
    disabled: c.plain,
    menu: [
      ...(c.signature.trim() ? [{ id: 'sig-insert', label: 'Signature', onClick: c.insertSignature }] : [{ id: 'sig-none', label: 'No signature set', disabled: true, onClick: () => undefined }]),
      ...(c.editSignatures ? [{ id: 'sig-edit', label: 'Signatures...', onClick: c.editSignatures }] : []),
    ],
  };
  const pictures: CItem = { id: 'pictures', name: 'Pictures', icon: <Image16Regular />, size: 'small', iconOnly: false, ghost: true, disabled: dis, onClick: c.insertPicture };
  const emoji: CItem = { id: 'emoji', name: 'Emoji', icon: <Emoji16Regular />, size: 'small', iconOnly: false, ghost: true, disabled: dis, onClick: c.insertEmoji };
  // Table: Insert table, and (with the cursor in a table) 365's "Table options" (Insert above/below/left/right, Delete ...).
  const tableOp = (id: string, label: string, op: Parameters<Compose['tableOp']>[0]) => ({ id, label, disabled: !c.inTable, onClick: () => c.tableOp(op) });
  const table: CItem = {
    id: 'table',
    name: 'Table',
    icon: <Table16Regular />,
    size: 'small',
    iconOnly: false,
    ghost: true,
    disabled: dis,
    menu: [
      { id: 'table-insert', label: 'Insert table', onClick: c.insertTable },
      tableOp('tb-above', 'Insert above', 'insertAbove'),
      tableOp('tb-below', 'Insert below', 'insertBelow'),
      tableOp('tb-left', 'Insert left', 'insertLeft'),
      tableOp('tb-right', 'Insert right', 'insertRight'),
      tableOp('tb-delrows', 'Delete rows', 'deleteRows'),
      tableOp('tb-delcols', 'Delete columns', 'deleteColumns'),
      tableOp('tb-deltable', 'Delete table', 'deleteTable'),
    ],
  };
  const sens: { v: Sensitivity; label: string }[] = [
    { v: 'normal', label: 'Normal' },
    { v: 'personal', label: 'Personal' },
    { v: 'private', label: 'Private' },
    { v: 'confidential', label: 'Confidential' },
  ];
  const importance = (): CItem[] => [
    { id: 'importance-high', name: 'High importance', icon: <Important16Regular />, size: 'small', iconOnly: false, ghost: true, pressed: c.importance === 'high', onClick: () => c.setImportance(c.importance === 'high' ? 'normal' : 'high') },
    { id: 'importance-low', name: 'Low importance', icon: <ArrowDown16Regular />, size: 'small', iconOnly: false, ghost: true, pressed: c.importance === 'low', onClick: () => c.setImportance(c.importance === 'low' ? 'normal' : 'low') },
  ];
  const sensitivity: CItem = {
    id: 'sensitivity',
    name: 'Sensitivity',
    label: 'Sensitivity',
    icon: <LockClosed16Regular />,
    size: 'small',
    iconOnly: false,
    ghost: true,
    menu: sens.map((x) => ({ id: `sens-${x.v}`, label: x.label, checked: c.sensitivity === x.v, onClick: () => c.setSensitivity(x.v) })),
  };
  const large = (id: string, name: string, icon: ReactElement, over: Partial<CItem> = {}): CItem => ({ id, name, icon, size: 'large', ...over });
  const printDraft = large('print-draft', 'Print draft', <Print32Regular />, { onClick: c.printDraft });
  const check = large('check-accessibility', 'Check accessibility', <Accessibility32Regular />, { onClick: c.checkAccessibility });
  // Exchange SE keeps a message as MIME: "Download" offers the .eml (365 also offers .msg/.oft/.pdf).
  const download = large('download', 'Download', <ArrowDownload32Regular />, { menu: [{ id: 'download-eml', label: 'Download as EML', onClick: c.downloadDraft }] });
  // "More options" opens the Message options dialog: importance, sensitivity, the receipts and Show From.
  const autoFormat = large('auto-format-options', 'Auto format options', <TextEditStyleCharacterA32Regular />, { width: 68, onClick: c.autoFormatOptions });
  const more = large('more-options', 'More options', <MoreHorizontal32Regular />, { onClick: c.moreOptions });
  if (tab === 'message' || tab === 'format') {
    return [
      clipboard,
      basic,
      ...(tab === 'message'
        ? [
            { id: 'include', label: 'Include', cols: [[attach, link, signature], [pictures, emoji, table]] },
            { id: 'tags', label: 'Tags', cols: [[...importance(), sensitivity]] },
            { id: 'message-more', label: 'Message', cols: [printDraft, check, download, autoFormat, more] },
          ]
        : []),
    ];
  }
  if (tab === 'insert') {
    const big = (it: CItem, icon: ReactElement): CItem => ({ ...it, size: 'large', icon, iconOnly: undefined, ghost: undefined });
    return [
      {
        id: 'include',
        label: 'Include',
        cols: [
          big(attach, <Attach32Regular />),
          { ...big(link, <Link32Regular />), split: { name: 'Link', disabled: dis, menu: [{ id: 'link-insert', label: 'Link', onClick: c.insertLink }] } },
          big(signature, <Signature32Regular />),
          big(pictures, <Image32Regular />),
          big(table, <Table32Regular />),
        ],
      },
    ];
  }
  // Options (365's order): accessibility, delivery, importance, sensitivity, then print, plain text/HTML, save, download and
  // More options. Encrypt is not offered (no message encryption); the receipts and Show From are in "More options".
  return [
    { id: 'proofing', label: 'Proofing', cols: [check] },
    { id: 'delay', label: 'Delivery', cols: [large('schedule', c.scheduledAt ? 'Change scheduled time' : 'Schedule send', <CalendarClock32Regular />, { pressed: c.scheduledAt ? true : undefined, onClick: c.schedule }), ...(c.scheduledAt ? [large('unschedule', 'Cancel schedule', <Dismiss32Regular />, { onClick: c.cancelSchedule })] : [])] },
    { id: 'importance', label: 'Importance', cols: [importance()] },
    { id: 'sensitivity', label: 'Permissions', cols: [large('sensitivity', 'Sensitivity', <LockClosed32Regular />, { menu: sensitivity.menu })] },
    {
      id: 'message-options',
      label: 'Message',
      cols: [
        printDraft,
        large('plain-text', c.plain ? 'Switch to HTML' : 'Switch to plain text', c.plain ? <Document32Regular /> : <TextT32Regular />, { width: c.plain ? undefined : 81, onClick: () => c.setPlain(!c.plain) }),
        large('save-draft', 'Save draft', <Save32Regular />, { onClick: c.saveDraft }),
        download,
        autoFormat,
        more,
      ],
    },
  ];
}

/** The Simplified Home tab: the commands in 365's order, the first six with their labels (capture ribbon-simplified-home). */
export function homeSimple(p: HomeParts): CItem[] {
  const { find } = p;
  const labeled = (it: CItem): CItem => ({ ...it, iconOnly: false });
  const icon = (it: CItem): CItem => ({ ...it, iconOnly: true });
  const items: CItem[] = [
    {
      id: 'new',
      name: 'New mail',
      icon: <Compose20Regular />,
      size: 'large',
      primary: true,
      width: 107,
      group: 'new',
      onClick: p.newMail,
      disabled: !p.newMail,
      split: { name: 'Expand to see more New options', menu: p.newMenu, minWidth: 174 },
    },
    labeled({ ...from(find, 'delete', { name: 'Delete', icon: <Delete20Regular />, size: 'large', group: 'delete', split: { name: 'Expand to see delete options', menu: p.deleteMenu, disabled: p.none } }) }),
    labeled(from(find, 'archive', { name: 'Archive', icon: <Archive20Regular />, size: 'large', group: 'delete' })),
    ...(find('sweep') ? [labeled(from(find, 'sweep', { name: 'Sweep', icon: <Broom20Regular />, size: 'large', group: 'delete' }))] : []),
    labeled({ ...from(find, 'move', { name: 'Move to', icon: <FolderArrowRight20Regular />, size: 'large', group: 'move' }), menu: p.moveMenu, disabled: find('move')?.disabled }),
    icon(from(find, 'junk', { name: p.inJunk ? 'Not junk' : 'Report junk', icon: <ShieldError20Regular />, size: 'large', group: 'report' })),
    ...(p.inJunk ? [] : [icon(from(find, 'phishing', { name: 'Report phishing', icon: <ShieldError20Filled />, size: 'large', group: 'report' }))]),
    icon(from(find, 'reply', { name: 'Reply', icon: <ArrowReply20Regular />, size: 'large', group: 'respond' })),
    icon(from(find, 'replyall', { name: 'Reply all', icon: <ArrowReplyAll20Regular />, size: 'large', group: 'respond' })),
    icon(from(find, 'forward', { name: 'Forward', icon: <ArrowForward20Regular />, size: 'large', group: 'respond', split: { name: 'Expand to see forward options', menu: [{ id: 'fwd', label: 'Forward', onClick: () => find('forward')?.onClick?.() }], disabled: find('forward')?.disabled } })),
    ...(p.quickSteps ? [{ id: 'quicksteps', name: 'Quick steps', icon: <span />, size: 'large' as const, group: 'quicksteps', custom: p.quickStepsSimple }] : []),
    { ...labeled(from(find, 'read', { name: 'Read / Unread', icon: <MailRead20Regular />, size: 'large', group: 'tags' })), width: 125 },
    icon(from(find, 'categorize', { name: 'Categorize', icon: <TagMultiple20Regular />, size: 'large', group: 'tags', menuFrom: true })),
    icon(from(find, 'flag', { name: 'Flag / Unflag', icon: <Flag20Regular />, size: 'large', group: 'tags', split: { name: 'Expand to see flag options', menu: p.flagMenu, disabled: p.none } })),
    ...(find('pin') ? [icon(from(find, 'pin', { name: 'Pin / Unpin', icon: <Pin20Regular />, size: 'large', group: 'tags' }))] : []),
    icon(from(find, 'print', { name: 'Print', icon: <Print20Regular />, size: 'large', group: 'print' })),
    icon(from(find, 'undo', { name: 'Undo', icon: <ArrowUndo20Regular />, size: 'large', group: 'undo' })),
    // 365 keeps these in "More options" at its width.
    { ...from(find, 'ignore', { name: 'Ignore', icon: <DismissCircle20Regular />, size: 'small' }), overflowOnly: true },
    { ...from(find, 'block', { name: 'Block', icon: <PersonProhibited20Regular />, size: 'small', menuFrom: true }), menu: p.blockMenu, overflowOnly: true },
    { ...from(find, 'meeting', { name: 'Meeting', icon: <CalendarAdd20Regular />, size: 'small' }), overflowOnly: true },
    { ...from(find, 'rules', { name: 'Rules', icon: <FolderMail20Regular />, size: 'small', menuFrom: true }), overflowOnly: true },
  ];
  return items;
}

export function viewSimple(find: Find): CItem[] {
  const m = (id: string, over: Omit<CItem, 'id' | 'onClick' | 'disabled' | 'pressed'>) => ({ ...from(find, id, { menuFrom: true, ...over }), iconOnly: false });
  return [
    { ...from(find, 'viewsettings', { name: 'View settings', icon: <Settings20Regular />, size: 'large', group: 'settings' }), iconOnly: false },
    m('messages', { name: 'Messages', icon: <ChatMultiple20Regular />, size: 'large', group: 'messages' }),
    { ...from(find, 'zoom', { name: 'Zoom', icon: <ZoomIn20Regular />, size: 'large', group: 'messages', menuFrom: true, noChevron: true }), iconOnly: false },
    m('layout', { name: 'Layout', icon: <Board20Regular />, size: 'large', group: 'layout' }),
    m('folderpane', { name: 'Folder pane', icon: <PanelLeft20Regular />, size: 'large', group: 'layout' }),
    m('density', { name: 'Density', icon: <TextDensity20Regular />, size: 'large', group: 'layout' }),
    { ...m('ribbon', { name: 'Ribbon', icon: <Board20Regular />, size: 'large', group: 'layout' }), overflowOnly: true },
    { ...m('preview', { name: 'Message preview', icon: <TextDensity20Regular />, size: 'large', group: 'layout' }), overflowOnly: true },
  ];
}

export function helpSimple(find: Find): CItem[] {
  return [
    { ...from(find, 'help', { name: 'Help', icon: <QuestionCircle20Regular />, size: 'large', group: 'help' }), iconOnly: false },
    { ...from(find, 'shortcuts', { name: 'Keyboard shortcuts', icon: <QuestionCircle20Regular />, size: 'large', group: 'help' }), iconOnly: false },
  ];
}
