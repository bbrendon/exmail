// Insert > Table (size picker) and Insert > Emoji (categories) of the compose form, and the floating "Paste options"
// button. Strings from owa.consolidated.mail.runtime: "Insert table", "Insert table...", "Emoji", "Emoji picker",
// "Paste options", "Keep source formatting", "Merge formatting", "Keep text only".
import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Field, Menu, MenuItem, MenuList, MenuPopover, MenuTrigger, SpinButton, Tab, TabList, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ClipboardPaste20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import { EMOJI_GROUPS } from './emoji';
import type { PasteMode } from './paste';
import { MAX_TABLE_COLS, MAX_TABLE_ROWS, PICKER_COLS, PICKER_ROWS } from './tables';

const useStyles = makeStyles({
  grid: { display: 'grid', gridTemplateColumns: `repeat(${PICKER_COLS}, 22px)`, gap: '2px', marginBottom: tokens.spacingVerticalM },
  cell: { width: '22px', height: '22px', border: `1px solid ${tokens.colorNeutralStroke1}`, background: tokens.colorNeutralBackground1, padding: 0, cursor: 'pointer' },
  cellOn: { background: tokens.colorBrandBackground2, borderTopColor: tokens.colorBrandStroke1, borderRightColor: tokens.colorBrandStroke1, borderBottomColor: tokens.colorBrandStroke1, borderLeftColor: tokens.colorBrandStroke1 },
  caption: { minHeight: '20px', marginBottom: tokens.spacingVerticalS },
  custom: { display: 'flex', gap: tokens.spacingHorizontalM },
  emojiGrid: { display: 'grid', gridTemplateColumns: 'repeat(8, 1fr)', gap: '2px', maxHeight: '240px', overflowY: 'auto', marginTop: tokens.spacingVerticalS },
  emoji: { fontSize: '22px', lineHeight: '32px', border: 'none', background: 'transparent', cursor: 'pointer', borderRadius: tokens.borderRadiusMedium, ':hover': { background: tokens.colorNeutralBackground1Hover } },
  paste: { position: 'fixed', zIndex: 1000 },
});

export function TableDialog({ open, onClose, onInsert }: { open: boolean; onClose: () => void; onInsert: (rows: number, cols: number) => void }) {
  const styles = useStyles();
  const [hover, setHover] = useState<[number, number]>([0, 0]);
  const [rows, setRows] = useState(2);
  const [cols, setCols] = useState(2);
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface>
        <DialogBody>
          <DialogTitle>Insert table</DialogTitle>
          <DialogContent>
            <div className={styles.caption} aria-live="polite">
              {hover[0] ? `${hover[1]} x ${hover[0]} table` : ''}
            </div>
            <div className={styles.grid} role="grid" aria-label="Table size" onMouseLeave={() => setHover([0, 0])}>
              {Array.from({ length: PICKER_ROWS * PICKER_COLS }, (_, i) => {
                const r = Math.floor(i / PICKER_COLS) + 1;
                const c = (i % PICKER_COLS) + 1;
                return (
                  <button
                    key={i}
                    type="button"
                    className={mergeClasses(styles.cell, r <= hover[0] && c <= hover[1] && styles.cellOn)}
                    aria-label={`${c} columns, ${r} rows`}
                    onMouseEnter={() => setHover([r, c])}
                    onFocus={() => setHover([r, c])}
                    onClick={() => onInsert(r, c)}
                  />
                );
              })}
            </div>
            <div className={styles.custom}>
              <Field label="Insert table...">
                <div className={styles.custom}>
                  <SpinButton aria-label="Rows" value={rows} min={1} max={MAX_TABLE_ROWS} onChange={(_, d) => setRows(d.value ?? Number(d.displayValue) ?? 2)} />
                  <SpinButton aria-label="Columns" value={cols} min={1} max={MAX_TABLE_COLS} onChange={(_, d) => setCols(d.value ?? Number(d.displayValue) ?? 2)} />
                </div>
              </Field>
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={() => onInsert(rows, cols)}>
              Insert
            </Button>
            <Button appearance="secondary" onClick={onClose}>
              Cancel
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

export function EmojiDialog({ open, onClose, onPick }: { open: boolean; onClose: () => void; onPick: (emoji: string) => void }) {
  const styles = useStyles();
  const [group, setGroup] = useState(EMOJI_GROUPS[0].id);
  const g = EMOJI_GROUPS.find((x) => x.id === group) ?? EMOJI_GROUPS[0];
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface aria-label="Emoji picker">
        <DialogBody>
          <DialogTitle>Emoji</DialogTitle>
          <DialogContent>
            <TabList size="small" selectedValue={group} onTabSelect={(_, d) => setGroup(String(d.value))}>
              {EMOJI_GROUPS.map((x) => (
                <Tab key={x.id} value={x.id}>
                  {x.label}
                </Tab>
              ))}
            </TabList>
            <div className={styles.emojiGrid} role="listbox" aria-label={g.label}>
              {g.emoji.map((e) => (
                <button key={e} type="button" className={styles.emoji} aria-label={e} onClick={() => onPick(e)}>
                  {e}
                </button>
              ))}
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="secondary" onClick={onClose}>
              Close
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** The button that follows a paste; its menu re-renders the same clipboard content. */
export function PasteOptionsButton({ x, y, current, onChoose }: { x: number; y: number; current: PasteMode; onChoose: (m: PasteMode) => void }) {
  const styles = useStyles();
  const items: { m: PasteMode; label: string }[] = [
    { m: 'source', label: 'Keep source formatting' },
    { m: 'merge', label: 'Merge formatting' },
    { m: 'text', label: 'Keep text only' },
  ];
  return (
    <div className={styles.paste} style={{ left: x, top: y }}>
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <Button size="small" icon={<ClipboardPaste20Regular />} aria-label="Paste options" title="Paste options" onMouseDown={(e) => e.preventDefault()} />
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            {items.map((i) => (
              <MenuItem key={i.m} onClick={() => onChoose(i.m)} aria-checked={current === i.m} role="menuitemradio">
                {i.label}
              </MenuItem>
            ))}
          </MenuList>
        </MenuPopover>
      </Menu>
    </div>
  );
}
