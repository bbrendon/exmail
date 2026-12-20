// analysis/95-webmail.md §2.4 folder pane; right-click menu per folder (Create new subfolder, Rename, Delete folder,
// Change folder count, Move, Empty folder for Deleted Items and Junk Email, Mark all as read, Add to / Remove from
// Favorites, Move up / down (favourites), Open in new tab (365's folder menu order); "Create new folder"
// on the mailbox root) with inline name editing as in Outlook; messages dragged from the list drop onto a folder.

import {
  Button,
  Input,
  Menu,
  MenuItem,
  MenuItemRadio,
  MenuList,
  MenuPopover,
  MenuTrigger,
  MessageBar,
  MessageBarActions,
  MessageBarBody,
  Spinner,
  Tree,
  TreeItem,
  TreeItemLayout,
  makeStyles,
  mergeClasses,
  tokens,
  type PositioningVirtualElement,
  type TreeItemValue,
  type TreeOpenChangeData,
} from '@fluentui/react-components';
import {
  Archive20Regular,
  ArrowDown20Regular,
  ArrowUp20Regular,
  Broom20Regular,
  FolderArrowRight20Regular,
  Open20Regular,
  NumberSymbol20Regular,
  Delete20Regular,
  FolderAdd20Regular,
  FolderSearch20Regular,
  MailRead20Regular,
  Rename20Regular,
  StarAdd20Regular,
  StarOff20Regular,
  Drafts20Regular,
  Folder20Regular,
  MailInbox20Regular,
  PeopleTeam20Regular,
  History20Regular,
  MailProhibited20Regular,
  Note20Regular,
  Send20Regular,
  Share20Regular,
} from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState, type DragEvent, type KeyboardEvent, type MouseEvent, type ReactElement } from 'react';
import { useNavigate } from 'react-router-dom';
import { ApiError } from '../api/client';
import { useApi } from '../api/context';
import { useDebouncedLiveEvents } from '../api/live';
import { AssignPolicySubmenu } from './AssignPolicy';
import type { MailFolder, SharedMailbox, User } from '../api/types';
import { currentMailbox, mailboxUrl } from '../mailbox';
import { favoriteFolders, favoriteRef } from './favorites';
import { FolderMoveDialog } from './organize/FolderMoveDialog';
import { FolderPermissionsDialog } from './organize/FolderPermissions';
import { DRAG_TYPE } from './MessageList';
import { MailApi } from './organize/api';
import { useEscapeToClose } from './organize/useEscape';
import { ConfirmDialog, type Confirm } from './organize/ConfirmDialog';
import { isSearchFolder, isSearchRoot } from './searchFolders';
import { cleanFolderName, deleteQuestion, emptyQuestion, isUserFolder, parseDragIds } from './organize/folderOps';
import { defaultCountMode, folderCount, itemCountText, folderPath, loadCountModes, matchesRoute, saveCountModes, sortFolders, type CountMode } from './folders';
import { owa } from '../theme';

const ACCOUNT = 'account';
const FAVORITES = 'favorites';
const SHARED = 'shared';
/** The section rows: a click opens or closes them. */
const isSection = (v: TreeItemValue) => v === ACCOUNT || v === FAVORITES || v === SHARED;
type Section = 'fav' | 'tree';
const key = (section: Section, f: MailFolder) => `${section}:${f.id}`;
/** The folder id of a tree value made by `key`. */
const idOf = (value: TreeItemValue) => String(value).replace(/^(fav|tree):/, '');

const icons: Record<string, ReactElement> = {
  inbox: <MailInbox20Regular />,
  drafts: <Drafts20Regular />,
  sentitems: <Send20Regular />,
  deleteditems: <Delete20Regular />,
  junkemail: <MailProhibited20Regular />,
  archive: <Archive20Regular />,
  notes: <Note20Regular />,
  conversationhistory: <History20Regular />,
  searchfolders: <FolderSearch20Regular />,
};

// analysis/95-webmail.md §2.4: 214px pane; 188x28 items with an 8px inset, radius 4; selected
// colorNeutralBackground6; 20px folder icons, 12px chevrons; unread counts 12/600 in OWA's --themeDark.
const useStyles = makeStyles({
  root: { display: 'flex', flexDirection: 'column', minHeight: 0, flex: 1, overflowY: 'auto', padding: '15px 18px 8px 8px', scrollbarGutter: 'stable' },
  tree: { rowGap: 0 },
  section: {
    height: '28px',
    minHeight: '28px',
    borderRadius: tokens.borderRadiusMedium,
    fontWeight: tokens.fontWeightSemibold,
    color: tokens.colorNeutralForeground1,
    '& .fui-TreeItemLayout__expandIcon': { minWidth: '29px', width: '29px', '& svg': { width: '12px', height: '12px' } },
  },
  sectionName: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  folder: {
    height: '28px',
    minHeight: '28px',
    paddingRight: '8px',
    borderRadius: tokens.borderRadiusMedium,
    border: `${tokens.strokeWidthThin} solid transparent`,
    boxSizing: 'border-box',
    color: tokens.colorNeutralForeground2,
    '& .fui-TreeItemLayout__expandIcon': { minWidth: '29px', width: '29px', '& svg': { width: '12px', height: '12px' } },
    '& .fui-TreeItemLayout__iconBefore': { width: '26px', height: '26px', justifyContent: 'center', marginRight: 0 },
    '& .fui-TreeItemLayout__aside': { padding: 0 },
  },
  // The folder icon at x 29 of the item, the name at x 55 (a branch's chevron takes the first 29px); 16px per level.
  leaf: { paddingLeft: 'calc((var(--fluent-TreeItem--level, 2) - 2) * 16px + 29px)' },
  branch: { paddingLeft: 'calc((var(--fluent-TreeItem--level, 2) - 2) * 16px)' },
  selected: {
    backgroundColor: owa('folderSelected'),
    color: tokens.colorNeutralForeground1,
    ':hover': { backgroundColor: owa('folderSelected') },
  },
  selectedName: { fontWeight: tokens.fontWeightSemibold },
  unread: { fontWeight: tokens.fontWeightSemibold },
  count: { color: owa('folderCount'), fontSize: tokens.fontSizeBase200, lineHeight: tokens.lineHeightBase200, fontWeight: tokens.fontWeightSemibold },
  name: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  status: { padding: tokens.spacingHorizontalM },
  // A folder under a dragged message.
  dropTarget: { outline: `${tokens.strokeWidthThick} solid ${tokens.colorCompoundBrandStroke}`, outlineOffset: '-2px' },
  editor: { width: '100%', minWidth: 0, height: '24px' },
});

type Editing = { kind: 'new'; parent: string | null } | { kind: 'rename'; id: string };

/** The folder name box of Create new (sub)folder and Rename: Enter or leaving it commits, Esc cancels. */
function NameEditor({ initial, label, onDone }: { initial: string; label: string; onDone: (name: string | null) => void }) {
  const styles = useStyles();
  const [value, setValue] = useState(initial);
  const [done, setDone] = useState(false);
  const finish = (v: string | null) => {
    if (done) return;
    setDone(true);
    onDone(v);
  };
  return (
    <Input
      className={styles.editor}
      size="small"
      autoFocus
      aria-label={label}
      value={value}
      maxLength={256}
      onFocus={(e) => e.currentTarget.select()}
      onChange={(_, d) => setValue(d.value)}
      onClick={(e: MouseEvent) => e.stopPropagation()}
      onKeyDown={(e: KeyboardEvent) => {
        e.stopPropagation();
        if (e.key === 'Enter') finish(value);
        else if (e.key === 'Escape') finish(null);
      }}
      onBlur={() => finish(value)}
    />
  );
}

export interface FolderPaneProps {
  user: User;
  route: { wellKnown?: string; id?: string };
  /** The folder list (top level) once loaded, for the view to find the selected folder. */
  onLoaded?: (folders: MailFolder[]) => void;
  /** A child folder list once loaded. */
  onChildrenLoaded?: (folders: MailFolder[]) => void;
  /** The Favorites (favourite refs, see favorites.ts). */
  favorites: readonly string[];
  /** After a click on a folder (the narrow layout closes the pane). */
  onNavigate?: () => void;
  /** Messages dropped onto a folder (drag and drop from the list). */
  onDropMessages?: (folder: MailFolder, ids: string[]) => void;
  /** Add to / Remove from Favorites of the folder menu. */
  onToggleFavorite?: (ref: string) => void;
  /** Move up / Move down of a favourite's menu. */
  onMoveFavorite?: (ref: string, dir: 'up' | 'down') => void;
  /** A folder was deleted or moved away (the view leaves it when it was open). */
  onFolderGone?: (f: MailFolder) => void;
}

export function FolderPane({ user, route, onLoaded, onChildrenLoaded, favorites, onNavigate, onDropMessages, onToggleFavorite, onMoveFavorite, onFolderGone }: FolderPaneProps) {
  const styles = useStyles();
  const api = useApi();
  const mailApi = useMemo(() => new MailApi(api), [api]);
  const [menu, setMenu] = useState<{ folder: MailFolder | null; x: number; y: number; section?: Section } | null>(null);
  const [editing, setEditing] = useState<Editing | null>(null);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  const [opError, setOpError] = useState<string | null>(null);
  const [moving, setMoving] = useState<MailFolder | null>(null);
  const [sharing, setSharing] = useState<MailFolder | null>(null);
  const [countModes, setCountModes] = useState<Record<string, CountMode>>(() => loadCountModes());
  const [dropOn, setDropOn] = useState<string | null>(null);
  const navigate = useNavigate();
  const [roots, setRoots] = useState<MailFolder[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [children, setChildren] = useState<Record<string, MailFolder[] | 'loading' | 'error'>>({});
  const [open, setOpen] = useState<Set<TreeItemValue>>(() => new Set([FAVORITES, ACCOUNT, SHARED]));
  // Which copy of a favourite folder was clicked (Favorites or the mailbox tree): that one shows as selected.
  const [selectedIn, setSelectedIn] = useState<Section>('fav');
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let live = true;
    setError(null);
    api.mailFolders().then(
      (list) => {
        if (!live) return;
        const sorted = sortFolders(list);
        setRoots(sorted);
        onLoaded?.(sorted);
      },
      (e: unknown) => live && setError(e instanceof Error ? e.message : 'The folders could not be loaded.'),
    );
    return () => {
      live = false;
    };
  }, [api, attempt, onLoaded]);

  // The other mailboxes the user has full access to; each opens in its own tab. Not repeated inside one of those.
  const [shared, setShared] = useState<SharedMailbox[]>([]);
  useEffect(() => {
    if (currentMailbox.address !== null) return;
    let live = true;
    api.sharedMailboxes().then(
      (list) => live && setShared(list),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [api]);
  const openMailbox = (m: SharedMailbox) => window.open(mailboxUrl(m.mail), '_blank', 'noopener');

  // New counts (and folders): after any change in the mailbox and after a folder command.
  const reload = () => {
    api.mailFolders().then(
      (list) => {
        const sorted = sortFolders(list);
        setRoots(sorted);
        onLoaded?.(sorted);
      },
      () => undefined,
    );
    for (const [id, kids] of Object.entries(children)) {
      if (!Array.isArray(kids)) continue;
      api.childFolders(id).then(
        (list) => {
          const sorted = sortFolders(list);
          setChildren((c) => ({ ...c, [id]: sorted }));
          onChildrenLoaded?.(sorted);
        },
        // A folder that is gone (deleted, or moved away with its parent) has no children to show.
        () => setChildren((c) => {
          const n = { ...c };
          delete n[id];
          return n;
        }),
      );
    }
  };
  useDebouncedLiveEvents(reload, 300);

  const loadChildren = useCallback(
    (f: MailFolder) => {
      setChildren((c) => ({ ...c, [f.id]: 'loading' }));
      api.childFolders(f.id).then(
        (list) => {
          const sorted = sortFolders(list);
          setChildren((c) => ({ ...c, [f.id]: sorted }));
          onChildrenLoaded?.(sorted);
        },
        () => setChildren((c) => ({ ...c, [f.id]: 'error' })),
      );
    },
    [api, onChildrenLoaded],
  );

  const onOpenChange = (_: unknown, data: TreeOpenChangeData) => {
    // A click on a folder opens it in the view; only the chevron and the arrow keys expand or collapse it.
    if (data.type === 'Click' && !isSection(data.value)) return;
    setOpen(new Set(data.openItems));
  };

  const findFolder = (value: TreeItemValue): MailFolder | undefined => {
    const id = idOf(value);
    const all = [...(roots ?? []), ...Object.values(children).flatMap((c) => (Array.isArray(c) ? c : []))];
    return all.find((f) => f.id === id);
  };

  // Load the children of a folder when it is first opened.
  useEffect(() => {
    for (const v of open) {
      if (isSection(v) || String(v).startsWith('fav:')) continue;
      const f = findFolder(v);
      if (f && children[f.id] === undefined) loadChildren(f);
    }
  }, [open, roots]);

  const all = [...(roots ?? []), ...Object.values(children).flatMap((c) => (Array.isArray(c) ? c : []))];
  const favs = favoriteFolders(favorites, all);
  const routeFolder = all.find((f) => matchesRoute(f, route));
  const routeIsFavorite = routeFolder !== undefined && favs.some((f) => f.id === routeFolder.id);

  const failed = (e: unknown, text: string) => setOpError(e instanceof ApiError && e.status === 409 ? 'A folder with the same name already exists here.' : text);
  const done = () => {
    setOpError(null);
    reload();
  };
  const commitNew = (parent: string | null, typed: string | null) => {
    setEditing(null);
    const name = typed === null ? null : cleanFolderName(typed);
    if (!name) return;
    mailApi.createFolder(name, parent ?? undefined).then(done, (e: unknown) => failed(e, `Couldn't create "${name}".`));
  };
  const commitRename = (f: MailFolder, typed: string | null) => {
    setEditing(null);
    const name = typed === null ? null : cleanFolderName(typed);
    if (!name || name === f.displayName) return;
    mailApi.renameFolder(f.id, name).then(done, (e: unknown) => failed(e, `Couldn't rename "${f.displayName}".`));
  };
  const startNew = (parent: MailFolder | null) => {
    setOpError(null);
    if (parent) {
      setOpen((o) => new Set([...o, key('tree', parent)]));
      if (children[parent.id] === undefined && parent.childFolderCount > 0) loadChildren(parent);
    }
    setEditing({ kind: 'new', parent: parent?.id ?? null });
  };
  const newFolderItem = (parent: string | null) => (
    <TreeItem key={`new:${parent ?? 'root'}`} itemType="leaf" value={`new:${parent ?? 'root'}`}>
      <TreeItemLayout className={mergeClasses(styles.folder, styles.leaf)} iconBefore={<Folder20Regular />}>
        <NameEditor initial="" label={parent ? 'New subfolder name' : 'New folder name'} onDone={(name) => commitNew(parent, name)} />
      </TreeItemLayout>
    </TreeItem>
  );
  const askDelete = (f: MailFolder) =>
    setConfirm({
      title: 'Delete folder',
      // 365 `E1oZfd`: the messages of a search folder stay where they are.
      text: isSearchFolder(f) ? 'Are you sure you want to delete this search folder? The items contained in this folder will not be deleted.' : deleteQuestion(f, all),
      action: 'Delete',
      onConfirm: () =>
        mailApi.deleteFolder(f.id).then(
          () => {
            done();
            onFolderGone?.(f);
          },
          (e: unknown) => failed(e, `Couldn't delete "${f.displayName}".`),
        ),
    });
  const askEmpty = (f: MailFolder) =>
    setConfirm({
      title: 'Empty folder',
      text: emptyQuestion(f),
      action: 'Delete all',
      onConfirm: () => mailApi.emptyFolder(f.id).then(done, (e: unknown) => failed(e, `Couldn't delete "${f.displayName}".`)),
    });
  // 365 "Move": the folder list is complete (the unopened branches are fetched first).
  const startMove = async (f: MailFolder) => {
    setOpError(null);
    const seen = new Map<string, MailFolder[]>();
    const walk = async (list: readonly MailFolder[]) => {
      for (const k of list) {
        if (k.childFolderCount <= 0 || seen.has(k.id)) continue;
        const kids = Array.isArray(children[k.id]) ? (children[k.id] as MailFolder[]) : await api.childFolders(k.id).catch(() => []);
        seen.set(k.id, kids);
        await walk(kids);
      }
    };
    await walk(roots ?? []);
    setChildren((c) => ({ ...c, ...Object.fromEntries([...seen].filter(([id]) => c[id] === undefined)) }));
    setMoving(f);
  };
  const doMove = (f: MailFolder, dest: MailFolder) => {
    mailApi.moveFolder(f.id, dest.id).then(
      done,
      (e: unknown) => failed(e, `Couldn't move "${f.displayName}".`),
    );
  };
  const setCountMode = (f: MailFolder, mode: CountMode) =>
    setCountModes((m) => {
      const next = { ...m };
      if (mode === defaultCountMode(f.wellKnownName)) delete next[favoriteRef(f)];
      else next[favoriteRef(f)] = mode;
      saveCountModes(next);
      return next;
    });
  const menuTarget = useMemo<PositioningVirtualElement | undefined>(
    () => (menu ? { getBoundingClientRect: () => ({ x: menu.x, y: menu.y, top: menu.y, left: menu.x, bottom: menu.y, right: menu.x, width: 0, height: 0 }) as DOMRect } : undefined),
    [menu],
  );
  const closeMenu = useCallback(() => setMenu(null), []);
  useEscapeToClose(menu !== null, closeMenu);
  const menuFolder = menu?.folder ?? null;
  const menuFav = menuFolder ? favorites.includes(favoriteRef(menuFolder)) : false;

  const renderFolder = (f: MailFolder, section: Section): ReactElement => {
    // A favourite folder is selected in the section it was opened from (Favorites unless the tree's copy was clicked).
    const selected = matchesRoute(f, route) && (section === 'fav' ? selectedIn === 'fav' : !routeIsFavorite || selectedIn === 'tree');
    const creatingHere = section === 'tree' && editing?.kind === 'new' && editing.parent === f.id;
    const renaming = section === 'tree' && editing?.kind === 'rename' && editing.id === f.id;
    const branch = section === 'tree' && (f.childFolderCount > 0 || creatingHere);
    const kids = children[f.id];
    const icon = (f.wellKnownName && icons[f.wellKnownName]) || (isSearchFolder(f) ? <FolderSearch20Regular /> : <Folder20Regular />);
    const count = folderCount(f, countModes[favoriteRef(f)]);
    const label = [f.displayName, selected ? 'selected' : '', count?.label ?? ''].filter(Boolean).join(' ');
    return (
      <TreeItem key={key(section, f)} itemType={branch ? 'branch' : 'leaf'} value={key(section, f)} data-folder={f.wellKnownName ?? f.id} aria-label={label}>
        <TreeItemLayout
          className={mergeClasses(styles.folder, branch ? styles.branch : styles.leaf, selected && styles.selected, dropOn === key(section, f) && styles.dropTarget)}
          iconBefore={icon}
          aside={count && !renaming ? <span className={styles.count}>{count.text}</span> : undefined}
          onClick={() => {
            if (renaming) return;
            // The Search Folders node only holds the search folders: a click opens or closes it.
            if (isSearchRoot(f)) {
              setOpen((o) => {
                const n = new Set(o);
                if (!n.delete(key(section, f))) n.add(key(section, f));
                return n;
              });
              return;
            }
            setSelectedIn(section);
            navigate(folderPath(f));
            onNavigate?.();
          }}
          onContextMenu={(e: MouseEvent) => {
            e.preventDefault();
            if (!isSearchRoot(f)) setMenu({ folder: f, x: e.clientX, y: e.clientY, section });
          }}
          onDragOver={(e: DragEvent) => {
            if (!onDropMessages || !e.dataTransfer.types.includes(DRAG_TYPE)) return;
            e.preventDefault();
            e.dataTransfer.dropEffect = 'move';
            if (dropOn !== key(section, f)) setDropOn(key(section, f));
          }}
          onDragLeave={() => setDropOn((d) => (d === key(section, f) ? null : d))}
          onDrop={(e: DragEvent) => {
            setDropOn(null);
            if (!onDropMessages || !e.dataTransfer.types.includes(DRAG_TYPE)) return;
            e.preventDefault();
            const ids = parseDragIds(e.dataTransfer.getData(DRAG_TYPE));
            if (ids.length > 0) onDropMessages(f, ids);
          }}
          aria-current={selected ? 'page' : undefined}
          title={f.displayName}
        >
          {renaming ? (
            <NameEditor initial={f.displayName} label="Rename folder" onDone={(name) => commitRename(f, name)} />
          ) : (
            <span className={mergeClasses(styles.name, f.unreadItemCount > 0 && styles.unread, selected && styles.selectedName)}>{f.displayName}</span>
          )}
        </TreeItemLayout>
        {branch && (
          <Tree>
            {creatingHere && newFolderItem(f.id)}
            {Array.isArray(kids) ? (
              kids.map((k) => renderFolder(k, 'tree'))
            ) : creatingHere && f.childFolderCount === 0 ? null : (
              <TreeItem itemType="leaf" value={`${key(section, f)}:status`}>
                <TreeItemLayout>{kids === 'error' ? 'Could not load the folders.' : <Spinner size="extra-tiny" />}</TreeItemLayout>
              </TreeItem>
            )}
          </Tree>
        )}
      </TreeItem>
    );
  };

  const renameItem = menuFolder && (
    <MenuItem icon={<Rename20Regular />} disabled={!isUserFolder(menuFolder)} onClick={() => setEditing({ kind: 'rename', id: menuFolder.id })}>
      Rename
    </MenuItem>
  );
  const countMenu = menuFolder && (
    <Menu
      checkedValues={{ folderCount: [countModes[favoriteRef(menuFolder)] ?? defaultCountMode(menuFolder.wellKnownName)] }}
      onCheckedValueChange={(_, d) => {
        const m = d.checkedItems[0];
        if (m === 'unread' || m === 'total') setCountMode(menuFolder, m);
      }}
    >
      <MenuTrigger disableButtonEnhancement>
        <MenuItem icon={<NumberSymbol20Regular />}>Change folder count</MenuItem>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          <MenuItemRadio name="folderCount" value="unread">
            Show number of unread items
          </MenuItemRadio>
          <MenuItemRadio name="folderCount" value="total">
            Show number of total items
          </MenuItemRadio>
        </MenuList>
      </MenuPopover>
    </Menu>
  );
  // 365 keeps Empty on every folder (enabled while the folder has items); the server moves them to Deleted Items.
  const emptyItem = menuFolder && (
    <MenuItem icon={<Broom20Regular />} disabled={menuFolder.totalItemCount <= 0} onClick={() => askEmpty(menuFolder)}>
      Empty
    </MenuItem>
  );
  const readItem = menuFolder && (
    <MenuItem icon={<MailRead20Regular />} disabled={menuFolder.unreadItemCount <= 0} onClick={() => mailApi.markAllRead(menuFolder.id).then(done, () => setOpError("Couldn't mark all as read."))}>
      Mark all as read
    </MenuItem>
  );
  const openItem = menuFolder && (
    <MenuItem icon={<Open20Regular />} onClick={() => window.open(`${currentMailbox.base}${folderPath(menuFolder)}`, '_blank', 'noopener')}>
      Open in new tab
    </MenuItem>
  );

  return (
    <div className={styles.root}>
      {error && (
        <MessageBar intent="error" className={styles.status}>
          <MessageBarBody>{error}</MessageBarBody>
          <MessageBarActions>
            <Button size="small" onClick={() => setAttempt((a) => a + 1)}>
              Retry
            </Button>
          </MessageBarActions>
        </MessageBar>
      )}
      {!error && roots === null && <Spinner size="tiny" className={styles.status} label="Loading folders..." />}
      {roots !== null && (
        <Tree className={styles.tree} aria-label="Folders" openItems={open} onOpenChange={onOpenChange}>
          <TreeItem itemType="branch" value={FAVORITES} data-section="favorites">
            <TreeItemLayout className={styles.section}>
              <span className={styles.sectionName}>Favorites</span>
            </TreeItemLayout>
            <Tree>{favs.map((f) => renderFolder(f, 'fav'))}</Tree>
          </TreeItem>
          <TreeItem itemType="branch" value={ACCOUNT} data-section="mailbox">
            <TreeItemLayout
              className={styles.section}
              title={user.mail}
              onContextMenu={(e: MouseEvent) => {
                e.preventDefault();
                setMenu({ folder: null, x: e.clientX, y: e.clientY });
              }}
            >
              <span className={styles.sectionName}>{user.mail}</span>
            </TreeItemLayout>
            <Tree>
              {roots.map((f) => renderFolder(f, 'tree'))}
              {editing?.kind === 'new' && editing.parent === null && newFolderItem(null)}
            </Tree>
          </TreeItem>
          {shared.length > 0 && (
            <TreeItem itemType="branch" value={SHARED} data-section="shared">
              <TreeItemLayout className={styles.section}>
                <span className={styles.sectionName}>Shared mailboxes</span>
              </TreeItemLayout>
              <Tree>
                {shared.map((m) => (
                  <TreeItem
                    key={m.mail}
                    itemType="leaf"
                    value={`shared:${m.mail}`}
                    aria-label={`${m.displayName} opens in a new tab`}
                    onClick={() => openMailbox(m)}
                    onKeyDown={(e: KeyboardEvent) => e.key === 'Enter' && openMailbox(m)}
                  >
                    <TreeItemLayout className={mergeClasses(styles.folder, styles.leaf)} iconBefore={<PeopleTeam20Regular />} title={m.mail}>
                      <span className={styles.name}>{m.displayName}</span>
                    </TreeItemLayout>
                  </TreeItem>
                ))}
              </Tree>
            </TreeItem>
          )}
        </Tree>
      )}
      {opError && (
        <MessageBar intent="error" className={styles.status}>
          <MessageBarBody>{opError}</MessageBarBody>
        </MessageBar>
      )}
      {menu && (
        <Menu open onOpenChange={(_, d) => !d.open && setMenu(null)} positioning={{ target: menuTarget, position: 'below', align: 'start' }}>
          <MenuPopover data-testid="folder-menu">
            <MenuList>
              {menuFolder === null ? (
                <MenuItem icon={<FolderAdd20Regular />} onClick={() => startNew(null)}>
                  Create new folder
                </MenuItem>
              ) : (
                <>
                  {/* 365 (mail.runtime `KhxKXb` "{0} items ({1} unread)", `bFliNd` "{0} items", `S6sUbe` "{0} item"): an item count heads the menu. */}
                  <div role="presentation" data-testid="folder-menu-header" style={{ padding: '4px 12px 8px', fontSize: 12, color: 'var(--colorNeutralForeground3)' }}>
                    {itemCountText(menuFolder)}
                  </div>
                  {isSearchFolder(menuFolder) ? (
                    // A search folder holds no folders and no messages of its own: rename, delete, open (365 deletes it with its question `E1oZfd`).
                    <>
                      {renameItem}
                      <MenuItem icon={<Delete20Regular />} onClick={() => askDelete(menuFolder)}>
                        Delete
                      </MenuItem>
                      {openItem}
                    </>
                  ) : menu?.section === 'fav' ? (
                    // 365 "Favorites <folder> menu": Remove from Favorites first, Move up / down the list, no Create / Move / Delete / Sharing.
                    <>
                      <MenuItem icon={<StarOff20Regular />} onClick={() => onToggleFavorite?.(favoriteRef(menuFolder))}>
                        Remove from Favorites
                      </MenuItem>
                      {renameItem}
                      {countMenu}
                      {emptyItem}
                      {readItem}
                      <MenuItem icon={<ArrowUp20Regular />} disabled={favorites.indexOf(favoriteRef(menuFolder)) <= 0} onClick={() => onMoveFavorite?.(favoriteRef(menuFolder), 'up')}>
                        Move up the list
                      </MenuItem>
                      <MenuItem icon={<ArrowDown20Regular />} disabled={favorites.indexOf(favoriteRef(menuFolder)) >= favorites.length - 1} onClick={() => onMoveFavorite?.(favoriteRef(menuFolder), 'down')}>
                        Move down the list
                      </MenuItem>
                      {openItem}
                    </>
                  ) : (
                    <>
                      <MenuItem icon={<FolderAdd20Regular />} onClick={() => startNew(menuFolder)}>
                        Create new subfolder
                      </MenuItem>
                      {renameItem}
                      {countMenu}
                      <MenuItem icon={<FolderArrowRight20Regular />} disabled={!isUserFolder(menuFolder)} onClick={() => void startMove(menuFolder)}>
                        Move
                      </MenuItem>
                      <MenuItem icon={<Delete20Regular />} disabled={!isUserFolder(menuFolder)} onClick={() => askDelete(menuFolder)}>
                        Delete
                      </MenuItem>
                      {emptyItem}
                      {readItem}
                      {onToggleFavorite && (
                        <MenuItem icon={menuFav ? <StarOff20Regular /> : <StarAdd20Regular />} onClick={() => onToggleFavorite(favoriteRef(menuFolder))}>
                          {menuFav ? 'Remove from Favorites' : 'Add to Favorites'}
                        </MenuItem>
                      )}
                      {/* 365 lists Move up / Move down for every folder; the tree is sorted by name here, so only a favourite can move. */}
                      <MenuItem icon={<ArrowUp20Regular />} disabled={!menuFav || !onMoveFavorite || favorites.indexOf(favoriteRef(menuFolder)) <= 0} onClick={() => onMoveFavorite?.(favoriteRef(menuFolder), 'up')}>
                        Move up
                      </MenuItem>
                      <MenuItem icon={<ArrowDown20Regular />} disabled={!menuFav || !onMoveFavorite || favorites.indexOf(favoriteRef(menuFolder)) >= favorites.length - 1} onClick={() => onMoveFavorite?.(favoriteRef(menuFolder), 'down')}>
                        Move down
                      </MenuItem>
                      <MenuItem icon={<Share20Regular />} onClick={() => setSharing(menuFolder)}>
                        Sharing and permissions
                      </MenuItem>
                      <AssignPolicySubmenu kind="folder" id={menuFolder.id} onError={setOpError} />
                      {openItem}
                    </>
                  )}
                </>
              )}
            </MenuList>
          </MenuPopover>
        </Menu>
      )}
      <ConfirmDialog confirm={confirm} onClose={() => setConfirm(null)} />
      <FolderPermissionsDialog folder={sharing} onClose={() => setSharing(null)} />
      <FolderMoveDialog folder={moving} all={all} onMove={doMove} onClose={() => setMoving(null)} />
    </div>
  );
}
