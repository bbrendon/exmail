// The submenus of the message row menu and the reading pane's More menu in the shape of the live 365 captures
// (analysis/95-webmail.md §7.31): Move / Copy with a search box and the recent folders, Categorize with a search box
// and the master list in name order, Flag with radio items. 365 strings: owa.consolidated.mail.runtime locale
// ("Select a different folder", "Create a new folder", "Move to Other inbox", "Always move to Other inbox",
// "Move all messages from...", "Copy to clipboard", "New category", "Manage categories", "Set quick actions").

import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Field,
  Input,
  Menu,
  MenuItem,
  MenuItemRadio,
  MenuList,
  MenuPopover,
  MenuTrigger,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import {
  Alert20Regular,
  Checkmark16Regular,
  Checkmark20Regular,
  Copy16Regular,
  Copy20Regular,
  Dismiss20Regular,
  Flag20Regular,
  FlagOff20Regular,
  Folder16Regular,
  FolderAdd16Regular,
  FolderArrowRight16Regular,
  FolderArrowRight20Regular,
  FolderMail16Regular,
  MailInbox16Regular,
  Settings20Regular,
  Tag16Filled,
  Tag16Regular,
  TagMultiple20Regular,
} from '@fluentui/react-icons';
import { useState, type KeyboardEvent, type ReactElement, type ReactNode } from 'react';
import type { MailFolder, MasterCategory, MessageSummary } from '../../api/types';
import { owa } from '../../theme';
import type { MessageAutomation } from '../automation/MessageAutomation';
import { FLAG_CHOICES } from '../automation/FlagMenu';
import { categoryChecks } from '../categories/Categorize';
import { categoryColor } from '../categories/colors';
import { useMasterCategories } from '../categories/store';

const useStyles = makeStyles({
  move: { color: owa('menuMove') },
  moveList: { width: '240px', maxHeight: '60vh', overflowY: 'auto' },
  catList: { width: '225px', maxHeight: '60vh', overflowY: 'auto' },
  flagList: { minWidth: '144px' },
  searchRow: { position: 'relative', display: 'flex', alignItems: 'center', padding: '4px 8px' },
  moveInput: { boxSizing: 'border-box', width: '176px', height: '30px', border: `1px solid ${tokens.colorNeutralStroke1}`, borderRadius: '4px', paddingLeft: '8px', paddingRight: '28px', fontSize: '14px', backgroundColor: 'transparent', color: 'inherit', outlineStyle: 'none' },
  catInput: { boxSizing: 'border-box', width: '153px', height: '28px', border: `1px solid ${tokens.colorNeutralStroke1}`, borderRadius: '4px', paddingLeft: '8px', paddingRight: '28px', fontSize: '14px', backgroundColor: 'transparent', color: 'inherit', outlineStyle: 'none' },
  clear: { fontSize: '14px', position: 'absolute', right: '12px', width: '20px', height: '20px', padding: 0, border: 'none', background: 'transparent', color: 'inherit', cursor: 'pointer', display: 'inline-flex', alignItems: 'center', justifyContent: 'center' },
  folderRow: { display: 'flex', alignItems: 'center', gap: '8px' },
  catRow: { display: 'flex', alignItems: 'center', minWidth: 0 },
  catCheck: { boxSizing: 'border-box', width: '32px', display: 'inline-flex', paddingLeft: '8px', flexShrink: 0 },
  pick: { listStyle: 'none', margin: 0, padding: 0, maxHeight: '320px', overflowY: 'auto' },
});

/** Keys the menu list must not see while typing into its search box (it would move focus or close the submenu). */
function typing(e: KeyboardEvent): void {
  if (e.key === 'Escape' || e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Tab') return;
  e.stopPropagation();
}

function SearchRow({ kind, label, clearLabel, value, onChange }: { kind: 'move' | 'cat'; label: string; clearLabel: string; value: string; onChange: (v: string) => void }) {
  const styles = useStyles();
  return (
    <div className={styles.searchRow} role="presentation">
      <input
        type={kind === 'cat' ? 'search' : 'text'}
        className={kind === 'cat' ? styles.catInput : styles.moveInput}
        aria-label={undefined}
        placeholder={label}
        value={value}
        autoComplete="off"
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={typing}
      />
      <button type="button" className={styles.clear} aria-label={clearLabel} onClick={() => onChange('')}>
        <Dismiss20Regular />
      </button>
    </div>
  );
}

/** A plain submenu item (365 draws a chevron; `role: 'button'` is the reading pane menu's). */
export function Submenu({ label, icon, role, minWidth, children }: { label: string; icon?: ReactElement; role?: 'button'; minWidth?: number; children: ReactNode }) {
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={icon} {...(role ? { role } : {})}>
          {label}
        </MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList aria-label={label} style={minWidth ? { minWidth } : undefined}>
          {children}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

export interface MoveCopyProps {
  kind: 'move' | 'copy';
  messages: MessageSummary[];
  /** Folders a message can go to. */
  folders: MailFolder[];
  onPick: (f: MailFolder) => void;
  /** Opens the "Select a different folder" dialog. */
  onSelect: () => void;
  /** Opens the "Create a new folder" dialog. */
  onCreate: () => void;
  /** Move to Other inbox / Always move (Inbox with Focused Inbox on). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  /** Move all messages from... (a rule: the sender's mail always goes to the folder). */
  onMoveAll?: () => void;
  onClipboard?: () => void;
  /** Move only: Archive before the folder exists (the first use makes it). */
  onArchive?: () => void;
}

/** Move ▸ / Copy ▸ of the row menu (365 captures menu-row-move, menu-row-copy). */
export function MoveCopySubmenu({ kind, messages, folders, onPick, onSelect, onCreate, onClassify, onMoveAll, onClipboard, onArchive }: MoveCopyProps) {
  const styles = useStyles();
  const [q, setQ] = useState('');
  const query = q.trim().toLowerCase();
  // Recent folders: Deleted Items and Archive, as in the captures; a search lists every folder that matches.
  const here = (f: MailFolder) => kind === 'move' && messages.every((m) => m.parentFolderId === f.id);
  const recent = query ? folders.filter((f) => f.displayName.toLowerCase().includes(query)) : ['deleteditems', 'archive'].map((n) => folders.find((f) => f.wellKnownName === n)).filter((f): f is MailFolder => !!f);
  const shown: { key: string; name: string; run: () => void }[] = recent.filter((f) => !here(f)).map((f) => ({ key: f.id, name: f.displayName, run: () => onPick(f) }));
  if (!query && onArchive && !folders.some((f) => f.wellKnownName === 'archive')) shown.push({ key: 'archive', name: 'Archive', run: onArchive });
  const toOther = messages.every((m) => m.inferenceClassification !== 'other');
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={kind === 'move' ? <FolderArrowRight20Regular className={styles.move} /> : <Copy20Regular className={styles.move} />}>{kind === 'move' ? 'Move' : 'Copy'}</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList className={styles.moveList} aria-label={kind === 'move' ? 'Move' : 'Copy'}>
          <SearchRow kind="move" label="Search for a folder" clearLabel="Clear search" value={q} onChange={setQ} />
          {shown.map((f) => (
            <MenuItem key={f.key} onClick={f.run}>
              <span className={styles.folderRow}>
                <Folder16Regular />
                <span>{f.name}</span>
              </span>
            </MenuItem>
          ))}
          <MenuItem icon={<FolderMail16Regular />} onClick={onSelect}>
            Select a different folder
          </MenuItem>
          <MenuItem icon={<FolderAdd16Regular />} onClick={onCreate}>
            Create a new folder
          </MenuItem>
          {kind === 'move' && onClassify && (
            <>
              <MenuItem icon={<MailInbox16Regular />} onClick={() => onClassify(messages.map((m) => m.id), toOther, false)}>
                {toOther ? 'Move to Other inbox' : 'Move to Focused inbox'}
              </MenuItem>
              <MenuItem icon={<MailInbox16Regular />} onClick={() => onClassify(messages.map((m) => m.id), toOther, true)}>
                {toOther ? 'Always move to Other inbox' : 'Always move to Focused inbox'}
              </MenuItem>
            </>
          )}
          {kind === 'move' && onMoveAll && (
            <MenuItem icon={<FolderArrowRight16Regular />} onClick={onMoveAll}>
              Move all messages from...
            </MenuItem>
          )}
          {kind === 'copy' && onClipboard && (
            <MenuItem icon={<Copy16Regular />} onClick={onClipboard}>
              Copy to clipboard
            </MenuItem>
          )}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

export interface CategorizeRowProps {
  messages: readonly Pick<MessageSummary, 'categories'>[];
  onToggle: (name: string, on: boolean) => void;
  onNew: () => void;
  onManage: () => void;
}

/** The master list in name order (365's Categorize menu). */
export function sortedCategories(list: readonly MasterCategory[]): MasterCategory[] {
  return [...list].sort((a, b) => a.displayName.localeCompare(b.displayName));
}

/** Categorize ▸ of the row menu (365 capture menu-row-categorize): a search box, the categories, New / Manage. */
export function CategorizeRowSubmenu({ messages, onToggle, onNew, onManage }: CategorizeRowProps) {
  const styles = useStyles();
  const { list } = useMasterCategories();
  const [q, setQ] = useState('');
  const query = q.trim().toLowerCase();
  const rows = categoryChecks(sortedCategories(list), messages).filter((r) => !query || r.category.displayName.toLowerCase().includes(query));
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={<TagMultiple20Regular />}>Categorize</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList className={styles.catList} aria-label="Categorize">
          <SearchRow kind="cat" label="Search categories" clearLabel="clear" value={q} onChange={setQ} />
          {rows.map(({ category, checked }) => {
            const c = categoryColor(category.color);
            return (
              <MenuItem key={category.id} role="menuitemcheckbox" aria-checked={checked} onClick={() => onToggle(category.displayName, !checked)}>
                <span className={styles.catRow}>
                  {c.id === 'none' ? <Tag16Regular /> : <Tag16Filled style={{ color: c.bg }} />}
                  <span className={styles.catCheck}>{checked && <Checkmark16Regular />}</span>
                  <span>{category.displayName}</span>
                </span>
              </MenuItem>
            );
          })}
          <MenuItem onClick={onNew}>New category</MenuItem>
          <MenuItem onClick={onManage}>Manage categories</MenuItem>
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

export interface FlagRowProps {
  messages: MessageSummary[];
  automation: MessageAutomation;
  /** Mark complete (`true`) / Clear flag (`false`). */
  onComplete: (ms: MessageSummary[], complete: boolean) => void;
}

/** Flag ▸ of the row menu (365 capture menu-row-flag): radio dates, Add reminder, Mark complete, Clear flag, Set quick actions. */
export function FlagRowSubmenu({ messages, automation, onComplete }: FlagRowProps) {
  const styles = useStyles();
  const anyNotComplete = messages.some((m) => m.flag.flagStatus !== 'complete');
  const anyFlag = messages.some((m) => m.flag.flagStatus !== 'notFlagged');
  return (
    <Menu checkedValues={{ flagWhen: [] }} onCheckedValueChange={(_, d) => {
      const v = d.checkedItems[0];
      if (v === 'custom') automation.flagCustom(messages);
      else if (v) automation.flagWhen(messages, v as Parameters<MessageAutomation['flagWhen']>[1]);
    }}>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={<Flag20Regular />}>Flag</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList className={styles.flagList} aria-label="Flag">
          {FLAG_CHOICES.map((c) => (
            <MenuItemRadio key={c.when} name="flagWhen" value={c.when}>
              {c.label}
            </MenuItemRadio>
          ))}
          <MenuItemRadio name="flagWhen" value="custom">
            Custom
          </MenuItemRadio>
          <MenuItem icon={<Alert20Regular />} onClick={() => automation.addReminder(messages)}>
            Add reminder
          </MenuItem>
          <MenuItem icon={<Checkmark20Regular />} disabled={!anyNotComplete} onClick={() => onComplete(messages, true)}>
            Mark complete
          </MenuItem>
          <MenuItem icon={<FlagOff20Regular />} disabled={!anyFlag} onClick={() => onComplete(messages, false)}>
            Clear flag
          </MenuItem>
          <MenuItem icon={<Settings20Regular />} onClick={automation.setQuickActions}>
            Set quick actions
          </MenuItem>
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

/** A list of folders to choose from (Select a different folder, Move all messages from...). */
export function FolderPickDialog({ title, action, folders, onPick, onClose }: { title: string; action: string; folders: MailFolder[]; onPick: (f: MailFolder) => void; onClose: () => void }) {
  const styles = useStyles();
  const [sel, setSel] = useState<MailFolder | null>(null);
  return (
    <Dialog open onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>{title}</DialogTitle>
          <DialogContent>
            <ul className={styles.pick} role="listbox" aria-label="Folders">
              {folders.map((f) => (
                <li key={f.id} role="option" aria-selected={sel?.id === f.id}>
                  <Button appearance={sel?.id === f.id ? 'primary' : 'subtle'} icon={<Folder16Regular />} style={{ width: '100%', justifyContent: 'flex-start' }} onClick={() => setSel(f)} onDoubleClick={() => onPick(f)}>
                    {f.displayName}
                  </Button>
                </li>
              ))}
            </ul>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!sel} onClick={() => sel && onPick(sel)}>
              {action}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Create a new folder (a top-level folder), then the caller moves or copies the messages into it. */
export function NewFolderDialog({ onCreate, onClose }: { onCreate: (name: string) => Promise<void>; onClose: () => void }): ReactElement {
  const [name, setName] = useState('');
  const [error, setError] = useState('');
  const save = () => {
    const n = name.trim();
    if (!n) return;
    onCreate(n).then(onClose, () => setError("Couldn't create the folder."));
  };
  return (
    <Dialog open onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>Create a new folder</DialogTitle>
          <DialogContent>
            <Field label="Folder name" validationMessage={error || undefined}>
              <Input value={name} maxLength={256} autoFocus onChange={(_, d) => setName(d.value)} onKeyDown={(e) => e.key === 'Enter' && save()} />
            </Field>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!name.trim()} onClick={save}>
              Create
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
