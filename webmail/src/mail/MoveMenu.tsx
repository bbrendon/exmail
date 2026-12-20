// The Home ribbon's Move menu as live 365 draws it (capture menu-ribbon-move): a "Search for a folder" box, the recent
// folders (Deleted Items and Archive until others are used), "Create new folder" with its Save button, then "Move to
// Other inbox" / "Always move to Other inbox" (Focused Inbox) and "Select a different folder" (a folder list dialog).

import { Button, Dialog, DialogBody, DialogContent, DialogSurface, DialogTitle, MenuDivider, MenuItem, makeStyles, tokens } from '@fluentui/react-components';
import { Dismiss20Regular, Folder20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import type { MailFolder, MessageSummary } from '../api/types';
import { RibbonMenuSlot } from './MailRibbon';

const useStyles = makeStyles({
  root: { width: '266px', paddingTop: '4px' },
  search: { position: 'relative', display: 'flex', alignItems: 'center', margin: '0 8px 4px 9px', height: '30px' },
  input: { width: '196px', height: '30px', boxSizing: 'border-box', border: `1px solid ${tokens.colorNeutralStroke1}`, borderRadius: '4px', padding: '0 28px 0 8px', fontSize: '14px', fontFamily: 'inherit', background: 'transparent', color: 'inherit' },
  clear: { position: 'absolute', left: '172px', fontSize: '14px', width: '20px', height: '20px', padding: 0, border: 'none', background: 'transparent', cursor: 'pointer', display: 'flex', alignItems: 'center', justifyContent: 'center', color: 'inherit' },
  create: { display: 'flex', alignItems: 'center', height: '32px', padding: '0 8px 0 9px', columnGap: '8px' },
  createInput: { width: '143px', height: '32px', boxSizing: 'border-box', border: `1px solid ${tokens.colorNeutralStroke1}`, borderRadius: '4px', padding: '0 8px', fontSize: '14px', fontFamily: 'inherit', background: 'transparent', color: 'inherit' },
  save: { minWidth: '55px', width: '55px', height: '32px', fontWeight: tokens.fontWeightSemibold },
  item: { height: '32px', minHeight: '32px', paddingLeft: '10px', paddingRight: '16px', columnGap: 0, '& .fui-MenuItem__icon': { width: '30px', height: '23px', margin: 0, display: 'flex', alignItems: 'center' }, '& [data-icon-name="slot"]': { height: '23px' } },
  list: { display: 'flex', flexDirection: 'column', maxHeight: '60vh', overflowY: 'auto' },
});

const RECENT_KEY = 'exmail.webmail.recentMoveFolders';

export function recents(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(RECENT_KEY) ?? '[]') as unknown;
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string').slice(0, 5) : [];
  } catch {
    return [];
  }
}

function remember(id: string): void {
  try {
    localStorage.setItem(RECENT_KEY, JSON.stringify([id, ...recents().filter((x) => x !== id)].slice(0, 5)));
  } catch {
    // Storage blocked: no recent list.
  }
}

export interface MoveMenuProps {
  folders: MailFolder[];
  sel: MessageSummary[];
  onMove: (ids: string[], folderId: string) => void;
  /** Creates a folder under the mailbox root; answers it (undefined: could not). */
  onCreate?: (name: string) => Promise<MailFolder | undefined>;
  /** Focused Inbox is on: Move to Other inbox / Focused inbox (`always`: the sender's messages too). */
  onClassify?: (ids: string[], other: boolean, always: boolean) => void;
  /** "Select a different folder": the caller shows the folder list (the menu closes with the click). */
  onPick: () => void;
}

export function MoveMenu({ folders, sel, onMove, onCreate, onClassify, onPick }: MoveMenuProps) {
  const styles = useStyles();
  const [query, setQuery] = useState('');
  const [name, setName] = useState('');
  const ids = sel.map((m) => m.id);
  const usable = folders.filter((f) => !sel.every((x) => x.parentFolderId === f.id));
  const q = query.trim().toLowerCase();
  const recent = recents()
    .map((id) => usable.find((f) => f.id === id))
    .filter((f): f is MailFolder => !!f);
  const defaults = (['deleteditems', 'archive'] as const).flatMap((w) => usable.filter((f) => f.wellKnownName === w));
  const shown = q ? usable.filter((f) => f.displayName.toLowerCase().includes(q)).slice(0, 8) : (recent.length ? recent : defaults).slice(0, 5);
  const move = (f: MailFolder) => {
    remember(f.id);
    onMove(ids, f.id);
  };
  const toOther = sel.some((x) => x.inferenceClassification !== 'other');
  const stop = (e: { stopPropagation: () => void }) => e.stopPropagation();
  return (
    <div className={styles.root}>
      <div className={styles.search}>
        <input type="search" aria-label="Search for a folder" placeholder="Search for a folder" className={styles.input} value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={stop} />
        {(
          <button type="button" aria-label="clear" className={styles.clear} onClick={() => setQuery('')}>
            <Dismiss20Regular />
          </button>
        )}
      </div>
      <MenuDivider />
      {shown.map((f) => (
        <MenuItem key={f.id} className={styles.item} icon={<RibbonMenuSlot icon={<Folder20Regular />} />} onClick={() => move(f)}>
          {f.displayName}
        </MenuItem>
      ))}
      {onCreate && (
        <>
          <MenuDivider />
          <div className={styles.create}>
            <input type="text" aria-label="Create new folder" placeholder="Create new folder" className={styles.createInput} value={name} onChange={(e) => setName(e.target.value)} onKeyDown={stop} />
            <Button
              appearance="subtle"
              className={styles.save}
              disabled={!name.trim()}
              onClick={() =>
                void onCreate(name.trim()).then((f) => {
                  if (f) move(f);
                })
              }
            >
              Save
            </Button>
          </div>
        </>
      )}
      {onClassify && (
        <>
          <MenuDivider />
          <MenuItem className={styles.item} icon={<RibbonMenuSlot />} onClick={() => onClassify(ids, toOther, false)}>
            {toOther ? 'Move to Other inbox' : 'Move to Focused inbox'}
          </MenuItem>
          <MenuItem className={styles.item} icon={<RibbonMenuSlot />} onClick={() => onClassify(ids, toOther, true)}>
            {toOther ? 'Always move to Other inbox' : 'Always move to Focused inbox'}
          </MenuItem>
        </>
      )}
      <MenuItem className={styles.item} icon={<RibbonMenuSlot />} onClick={onPick}>
        Select a different folder
      </MenuItem>
    </div>
  );
}

/** "Select a different folder": every folder the messages can go to. */
export function MoveDialog({ open, folders, sel, onMove, onClose }: { open: boolean; folders: MailFolder[]; sel: MessageSummary[]; onMove: (ids: string[], folderId: string) => void; onClose: () => void }) {
  const styles = useStyles();
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>Move to</DialogTitle>
          <DialogContent className={styles.list}>
            {folders
              .filter((f) => !sel.every((x) => x.parentFolderId === f.id))
              .map((f) => (
                <Button
                  key={f.id}
                  appearance="subtle"
                  style={{ justifyContent: 'flex-start' }}
                  icon={<Folder20Regular />}
                  onClick={() => {
                    onClose();
                    remember(f.id);
                    onMove(
                      sel.map((m) => m.id),
                      f.id,
                    );
                  }}
                >
                  {f.displayName}
                </Button>
              ))}
          </DialogContent>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
