// "Categorize" (the ribbon, the rows' context menu and the reading pane's "More actions"): the master list with a check
// on the categories all the chosen messages have, then New category, Clear categories and Manage categories (texts from
// Outlook's English locale). The dialogs: a new category (name and colour, then applied to the messages) and the
// manage dialog (create, recolour, delete). Graph keeps a category's name once created, and so does this client.

import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Dropdown,
  Field,
  Input,
  Menu,
  MenuDivider,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  MessageBar,
  MessageBarBody,
  Option,
  Text,
  Tooltip,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Add20Regular, Checkmark16Regular, Delete20Regular, Tag20Filled, Tag20Regular, TagDismiss20Regular, TagMultiple20Regular } from '@fluentui/react-icons';
import { useState, type ReactElement } from 'react';
import { ApiError } from '../../api/client';
import type { MasterCategory, MessageSummary } from '../../api/types';
import { CATEGORY_COLORS, NO_COLOR, categoryColor } from './colors';
import { useMasterCategories } from './store';

const useStyles = makeStyles({
  submenu: { maxHeight: '60vh', overflowY: 'auto', minWidth: '200px' },
  check: { width: '16px', display: 'inline-flex' },
  swatch: { width: '14px', height: '14px', borderRadius: '50%', display: 'inline-block', border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`, flexShrink: 0 },
  list: { listStyle: 'none', margin: '8px 0', padding: 0, maxHeight: '320px', overflowY: 'auto' },
  item: { display: 'flex', alignItems: 'center', gap: '8px', padding: '4px 0', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  name: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  row: { display: 'flex', gap: '8px', alignItems: 'flex-end', flexWrap: 'wrap' },
});

/** A coloured tag icon of a category colour. */
export function TagIcon({ color }: { color: string }): ReactElement {
  const c = categoryColor(color);
  return c.id === 'none' ? <Tag20Regular /> : <Tag20Filled style={{ color: c.bg }} />;
}

/** The categories of the master list with whether every one of `messages` has it. */
export function categoryChecks(master: readonly MasterCategory[], messages: readonly Pick<MessageSummary, 'categories'>[]): { category: MasterCategory; checked: boolean }[] {
  return master.map((category) => ({
    category,
    checked: messages.length > 0 && messages.every((m) => (m.categories ?? []).some((c) => c.toLowerCase() === category.displayName.toLowerCase())),
  }));
}

export interface CategorizeHandlers {
  /** Add (`on`) or remove the category on the messages. */
  onToggle: (name: string, on: boolean) => void;
  onClear: () => void;
  onNew: () => void;
  onManage: () => void;
}

/** The nested "Categorize ▸" menu of the context menu and of "More actions". */
export function CategorizeSubmenu({ messages, ...h }: { messages: readonly Pick<MessageSummary, 'categories'>[] } & CategorizeHandlers) {
  const styles = useStyles();
  const { list } = useMasterCategories();
  const any = messages.some((m) => (m.categories ?? []).length > 0);
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={<TagMultiple20Regular />}>Categorize</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList className={styles.submenu} aria-label="Categorize">
          {categoryChecks(list, messages).map(({ category, checked }) => (
            <MenuItem
              key={category.id}
              role="menuitemcheckbox"
              aria-checked={checked}
              icon={<TagIcon color={category.color} />}
              secondaryContent={checked ? <Checkmark16Regular /> : undefined}
              onClick={() => h.onToggle(category.displayName, !checked)}
            >
              {category.displayName}
            </MenuItem>
          ))}
          {list.length > 0 && <MenuDivider />}
          <MenuItem icon={<Add20Regular />} onClick={h.onNew}>
            New category
          </MenuItem>
          <MenuItem icon={<TagDismiss20Regular />} disabled={!any} onClick={h.onClear}>
            Clear categories
          </MenuItem>
          <MenuItem icon={<TagMultiple20Regular />} onClick={h.onManage}>
            Manage categories
          </MenuItem>
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function ColorPicker({ value, onChange, label }: { value: string; onChange: (c: string) => void; label: string }) {
  const styles = useStyles();
  const all = [NO_COLOR, ...CATEGORY_COLORS];
  const current = categoryColor(value);
  return (
    <Field label={label}>
      <Dropdown
        value={current.name}
        selectedOptions={[current.id]}
        onOptionSelect={(_, d) => d.optionValue && onChange(d.optionValue)}
        style={{ minWidth: 160 }}
        button={{ 'aria-label': label }}
      >
        {all.map((c) => (
          <Option key={c.id} value={c.id} text={c.name}>
            <span className={styles.swatch} style={{ backgroundColor: c.id === 'none' ? 'transparent' : c.bg }} />
            {c.name}
          </Option>
        ))}
      </Dropdown>
    </Field>
  );
}

function errorText(e: unknown): string {
  if (e instanceof ApiError && e.status === 409) return 'A category with this name already exists.';
  if (e instanceof ApiError && e.status === 400) return 'Category names can have up to 255 characters and no commas.';
  return e instanceof Error ? e.message : 'The category could not be saved.';
}

/** New category: a name and a colour; `onCreated` gets the saved name (applied to the messages by the caller). */
export function NewCategoryDialog({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated: (name: string) => void }) {
  const styles = useStyles();
  const { create } = useMasterCategories();
  const [name, setName] = useState('');
  const [color, setColor] = useState('preset7');
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const close = () => {
    setName('');
    setError(undefined);
    onClose();
  };
  const save = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const c = await create(name.trim(), color);
      setName('');
      onCreated(c.displayName);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && close()}>
      <DialogSurface aria-label="New category">
        <DialogBody>
          <DialogTitle>New category</DialogTitle>
          <DialogContent>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <div className={styles.row}>
              <Field label="Name" style={{ flex: 1 }}>
                <Input value={name} maxLength={255} onChange={(_, d) => setName(d.value)} autoFocus onKeyDown={(e) => e.key === 'Enter' && name.trim() && void save()} />
              </Field>
              <ColorPicker label="Color" value={color} onChange={setColor} />
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!name.trim() || busy} onClick={() => void save()}>
              Save
            </Button>
            <Button onClick={close}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

/** Manage categories: the master list with each category's colour (changeable) and Delete, and Create category. */
export function ManageCategoriesDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const styles = useStyles();
  const { list, create, recolor, remove } = useMasterCategories();
  const [name, setName] = useState('');
  const [color, setColor] = useState('preset7');
  const [error, setError] = useState<string>();
  const run = (p: Promise<unknown>) => {
    setError(undefined);
    p.catch((e: unknown) => setError(errorText(e)));
  };
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface aria-label="Manage categories">
        <DialogBody>
          <DialogTitle>Manage categories</DialogTitle>
          <DialogContent>
            <Text size={200}>Categories are shared with Outlook and other apps that use your mailbox.</Text>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <ul className={styles.list} aria-label="Categories">
              {list.map((c) => (
                <li key={c.id} className={styles.item} data-category={c.displayName}>
                  <TagIcon color={c.color} />
                  <span className={styles.name}>{c.displayName}</span>
                  <Dropdown
                    size="small"
                    value={categoryColor(c.color).name}
                    selectedOptions={[c.color]}
                    onOptionSelect={(_, d) => d.optionValue && d.optionValue !== c.color && run(recolor(c.id, d.optionValue))}
                    button={{ 'aria-label': `Color of ${c.displayName}` }}
                    style={{ minWidth: 140 }}
                  >
                    {[NO_COLOR, ...CATEGORY_COLORS].map((k) => (
                      <Option key={k.id} value={k.id} text={k.name}>
                        <span className={styles.swatch} style={{ backgroundColor: k.id === 'none' ? 'transparent' : k.bg }} />
                        {k.name}
                      </Option>
                    ))}
                  </Dropdown>
                  <Tooltip content={`Delete ${c.displayName}`} relationship="label">
                    <Button appearance="subtle" size="small" icon={<Delete20Regular />} onClick={() => run(remove(c.id))} />
                  </Tooltip>
                </li>
              ))}
            </ul>
            <div className={styles.row}>
              <Field label="Create category" style={{ flex: 1 }}>
                <Input value={name} maxLength={255} placeholder="Name" onChange={(_, d) => setName(d.value)} />
              </Field>
              <ColorPicker label="New category color" value={color} onChange={setColor} />
              <Button
                icon={<Add20Regular />}
                disabled={!name.trim()}
                onClick={() =>
                  run(
                    create(name.trim(), color).then(() => {
                      setName('');
                    }),
                  )
                }
              >
                Add
              </Button>
            </div>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={onClose}>
              Done
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
