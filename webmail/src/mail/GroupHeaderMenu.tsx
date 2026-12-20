// The "Header action menu" of a message-list group header (365: owa.AppBoot MailListGroupHeader, aria-label string key
// `Oxg4Ce`; live capture 2026-12-19): a 24px button with a 16px "..." icon; its menu is Move >, Copy >, Delete, a
// separator, Mark as unread, Mark as read, Categorize >. Every command acts on every message of the group, so the
// rows of the group still on later pages are loaded first (`loadGroup`).

import { Button, Menu, MenuDivider, MenuItem, MenuList, MenuPopover, MenuTrigger } from '@fluentui/react-components';
import { Delete20Regular, MailRead20Regular, MailUnread20Regular, MoreHorizontal16Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import type { MailFolder, MessageSummary } from '../api/types';
import { shellVars, type ThemeName } from '../theme';
import { CategorizeRowSubmenu, FolderPickDialog, MoveCopySubmenu, NewFolderDialog } from './organize/rowSubmenus';

export interface GroupHeaderActions {
  onDelete: (ids: string[]) => void;
  onMove: (ids: string[], folderId: string) => void;
  onCopy: (ids: string[], folderId: string) => void;
  onRead: (ids: string[], read: boolean) => void;
  onCategorize: (ids: string[], name: string, on: boolean) => void;
  onNewCategory: (ids: string[]) => void;
  onManageCategories: () => void;
  onCreateFolder: (name: string) => Promise<MailFolder>;
}

export interface GroupHeaderMenuProps extends GroupHeaderActions {
  label: string;
  /** Loads the rest of the group (further pages) and returns all of its messages. */
  loadGroup: (label: string) => Promise<MessageSummary[]>;
  moveTargets: MailFolder[];
  theme: ThemeName;
  /** Open the menu at this point (365 MailListGroupHeader onContextMenu: right-click, the menu key, Shift+F10). */
  openAt?: { x: number; y: number };
  onOpenAtClose?: () => void;
}

export function GroupHeaderMenu({ label, loadGroup, moveTargets, theme, openAt, onOpenAtClose, ...act }: GroupHeaderMenuProps) {
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const [messages, setMessages] = useState<MessageSummary[] | null>(null);
  const [dialog, setDialog] = useState<{ kind: 'pick' | 'new'; copy: boolean; messages: MessageSummary[] } | null>(null);
  const change = (o: boolean) => {
    setOpen(o);
    if (!o) {
      setAt(null);
      onOpenAtClose?.();
      return;
    }
    setMessages(null);
    loadGroup(label).then(setMessages, () => setMessages([]));
  };
  useEffect(() => {
    if (!openAt) {
      // The list closed the menu it opened at a point (Escape on the header before the menu took the focus).
      setOpen((o) => (at ? false : o));
      setAt(null);
      return;
    }
    setAt(openAt);
    change(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [openAt]);
  const target = useMemo(() => (at ? { getBoundingClientRect: () => new DOMRect(at.x, at.y, 0, 0) } : undefined), [at]);
  const ready = messages !== null && messages.length > 0;
  const ms = messages ?? [];
  const ids = ms.map((m) => m.id);
  return (
    <>
      {dialog && dialog.kind === 'pick' && (
        <FolderPickDialog
          title={dialog.copy ? 'Copy to folder' : 'Move to folder'}
          action={dialog.copy ? 'Copy' : 'Move'}
          folders={moveTargets}
          onClose={() => setDialog(null)}
          onPick={(f) => {
            const to = dialog.messages.map((m) => m.id);
            setDialog(null);
            if (dialog.copy) act.onCopy(to, f.id);
            else act.onMove(to, f.id);
          }}
        />
      )}
      {dialog && dialog.kind === 'new' && (
        <NewFolderDialog
          onClose={() => setDialog(null)}
          onCreate={async (name) => {
            const f = await act.onCreateFolder(name);
            const to = dialog.messages.map((m) => m.id);
            if (dialog.copy) act.onCopy(to, f.id);
            else act.onMove(to, f.id);
          }}
        />
      )}
      <Menu open={open} onOpenChange={(_, d) => change(d.open)} positioning={{ position: 'below', align: at ? 'start' : 'end', autoSize: 'height', overflowBoundaryPadding: 8, target }}>
        <MenuTrigger disableButtonEnhancement>
          <Button className="wm-hdr-btn" appearance="transparent" size="small" title="Header action menu" aria-label="Header action menu" tabIndex={-1} icon={<MoreHorizontal16Regular />} style={{ minWidth: 24, width: 24, height: 24, padding: 0, visibility: open ? 'visible' : undefined }} />
        </MenuTrigger>
        <MenuPopover data-testid="group-header-menu" style={{ ...shellVars(theme), maxHeight: 'calc(100vh - 16px)', overflowY: 'auto' }}>
          <MenuList style={{ minWidth: 172 }}>
            {ready ? (
              <MoveCopySubmenu kind="move" messages={ms} folders={moveTargets} onPick={(f) => act.onMove(ids, f.id)} onSelect={() => setDialog({ kind: 'pick', copy: false, messages: ms })} onCreate={() => setDialog({ kind: 'new', copy: false, messages: ms })} />
            ) : (
              <MenuItem disabled>Move</MenuItem>
            )}
            {ready ? (
              <MoveCopySubmenu kind="copy" messages={ms} folders={moveTargets} onPick={(f) => act.onCopy(ids, f.id)} onSelect={() => setDialog({ kind: 'pick', copy: true, messages: ms })} onCreate={() => setDialog({ kind: 'new', copy: true, messages: ms })} />
            ) : (
              <MenuItem disabled>Copy</MenuItem>
            )}
            <MenuItem icon={<Delete20Regular />} disabled={!ready} onClick={() => act.onDelete(ids)}>
              Delete
            </MenuItem>
            <MenuDivider />
            <MenuItem icon={<MailUnread20Regular />} disabled={!ready} onClick={() => act.onRead(ids, false)}>
              Mark as unread
            </MenuItem>
            <MenuItem icon={<MailRead20Regular />} disabled={!ready} onClick={() => act.onRead(ids, true)}>
              Mark as read
            </MenuItem>
            {ready ? (
              <CategorizeRowSubmenu messages={ms} onToggle={(name, on) => act.onCategorize(ids, name, on)} onNew={() => act.onNewCategory(ids)} onManage={act.onManageCategories} />
            ) : (
              <MenuItem disabled>Categorize</MenuItem>
            )}
          </MenuList>
        </MenuPopover>
      </Menu>
    </>
  );
}
