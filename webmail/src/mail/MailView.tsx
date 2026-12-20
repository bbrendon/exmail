// Mail: the ribbon above the folder pane, the message list and the reading pane (analysis/95-webmail.md §2.2, §2.4,
// §3). Wide: three panes, the list 557px at 1465 and 380px at 1024. Narrow (below 860px): the folder pane opens over
// the list from the ribbon's hamburger, and an open message replaces the list (with previous / next / close).
// Writing (§2.7): New mail, Reply, Reply all and Forward open the compose form in place of the reading pane, as does a
// draft chosen in the list; the keyboard shortcuts of §4 (N, R / Ctrl+R, Shift+R / Ctrl+Shift+R, Shift+F /
// Ctrl+Shift+F) do the same.
// Search (§2.8): a search in the URL (`?search=`, set by the title bar's MailSearchBox) replaces the folder's list with
// its results, words highlighted, until "Exit search". Multi-select, the rows' context menu (§2.6), Archive and drag
// and drop onto folders act on the ticked messages, else the open one.
// Conversation view (§7.5, Outlook's default; Settings > Mail > Layout or View > Conversations): a row per conversation
// of the folder (Drafts and search results stay single messages); its actions act on all of its messages in the
// folder; the chevron lists the conversation's messages of every folder; the reading pane stacks them as cards.
// Settings applied here: the reading pane on the right, at the bottom or hidden (then a message replaces the list),
// the message height (density) and when an opened message is marked read.

import {
  Button,
  Checkbox,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  MessageBar,
  MessageBarBody,
  Tab,
  TabList,
  Text,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import { ArrowLeft20Regular, Star20Filled, Star20Regular, Add20Regular, TagDismiss20Regular, TagMultiple20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { takePendingDraft } from '../people/composeHook';
import { useLocation, useNavigate, useParams } from 'react-router-dom';
import { useApi } from '../api/context';
import { useDebouncedLiveEvents } from '../api/live';
import type { Collection, ConversationSummary, InferenceClass, MailFolder, Message, MessagePatch, MessageSummary, User } from '../api/types';
import { SettingsApi } from '../settings/api';
import { saveLocalPrefs, useLocalPrefs } from '../settings/local';
import { FONT_FAMILY, shellVars } from '../theme';
import { ManageCategoriesDialog, NewCategoryDialog, TagIcon, categoryChecks } from './categories/Categorize';
import { useMasterCategories, withCategory } from './categories/store';
import { ConversationApi, expandIds, patchThread, rowFromConversation, rowMessageIds, rowOf, type ListMessage } from './conversations';
import { ConversationPane } from './ConversationPane';
import type { MessageActions } from './MessageActions';
import type { MenuEntry } from './MailRibbon';
import { printMessage } from './print';
import { invalidateMailViewPrefs, markReadDelay, useMailViewPrefs, type ReadingPanePosition } from './viewPrefs';
import { ComposeApi, type AnswerKind } from './compose/api';
import { Compose, type ComposeController } from './compose/Compose';
import { DraftTabs, type DraftTab } from './compose/DraftTabs';
import { NARROW, useNarrow } from '../shell/media';
import type { ThemeName } from '../theme';
import { favoriteRef, loadFavorites, moveFavorite, saveFavorites, toggleFavorite } from './favorites';
import { FolderPane } from './FolderPane';
import { MailRibbon } from './MailRibbon';
import { FilterButton, SortControls } from './ListViewMenus';
import { FILTERS, columnsFor, effectiveSort, isPlain, loadSort, needsMessages, saveSort, showsPinned, viewQuery, type ListFilter, type Sort } from './listView';
import { GroupHeaderMenu } from './GroupHeaderMenu';
import { MessageList, type Mods } from './MessageList';
import { MailApi } from './organize/api';
import { MessageMenu } from './organize/MessageMenu';
import { folderPathOf } from './search/MailSearchBox';
import { highlightTerms, searchFromUrl } from './search/kql';
import { EMPTY, dragIds, forEachLimited, plainClick, prune, rangeClick, selectAll, selectAllState, selectedIds, toggleClick, type Selection } from './selection';
import { mailShortcut } from './shortcuts';
import { ShortcutsDialog } from './ShortcutsDialog';
import { useMessageExtras } from './messageExtras';
import { useAutomation } from './automation/useAutomation';
import { leaveMeetingPrefill, meetingOf } from './meetingPrefill';
import { saveReadingView, useReadingView } from './readingView';
import { useUndo } from './undo';
import { useSettings } from '../settings/context';
import { FocusedBar } from './FocusedBar';
import { ReadingPane } from './ReadingPane';
import { isSearchFolder } from './searchFolders';
import { matchesRoute, sortFolders } from './folders';
import { applyPatch, groupOf, moveSelection, rowMetrics, selectionAfterRemoval, type Grouping } from './messageList';

/** Messages per page of the list (the server allows at most 200). */
const PAGE = 100;
/** Results per page of a search. */
const SEARCH_PAGE = 50;
/** Width of the list's header, in pixels, from which the sort order has its own button and the column its name
 * (§2.4.1), and from which a list without a pane beside it names its filter too. */
const SORT_LABEL_WIDTH = 450;
const FILTER_LABEL_WIDTH = 625;
/** Requests of one bulk action running at once. */
const BULK_CONCURRENCY = 4;

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', flexDirection: 'column', minWidth: 0, minHeight: 0 },
  panes: { flex: 1, display: 'flex', minWidth: 0, minHeight: 0, position: 'relative' },
  folders: {
    width: '214px',
    marginLeft: '1px',
    flexShrink: 0,
    display: 'flex',
    flexDirection: 'column',
    minHeight: 0,
  },
  // Narrow: the folder pane lies over the list.
  foldersOverlay: {
    position: 'absolute',
    zIndex: 2,
    top: 0,
    bottom: 0,
    left: 0,
    marginLeft: 0,
    backgroundColor: tokens.colorNeutralBackground4,
    boxShadow: tokens.shadow16,
  },
  list: {
    width: 'var(--wm-list-w)',
    margin: '9px 0 0 5px',
    flexShrink: 0,
    display: 'flex',
    flexDirection: 'column',
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    minHeight: 0,
    overflow: 'hidden',
    [NARROW]: {
      width: 'auto',
      flex: 1,
      margin: '8px 9px 0 8px',
      border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
      borderBottom: 'none',
    },
  },
  listNoFolders: { marginLeft: '8px' },
  listHeader: {
    height: '55px',
    flexShrink: 0,
    boxSizing: 'border-box',
    display: 'flex',
    alignItems: 'center',
    gap: tokens.spacingHorizontalXS,
    padding: '0 16px 0 18px',
    backgroundColor: tokens.colorNeutralBackground1,
  },
  selectAll: { flexShrink: 0, marginRight: '6px' },
  pivot: { gap: '6px', padding: 0 },
  otherCount: { color: tokens.colorBrandForeground1, fontWeight: tokens.fontWeightSemibold },
  pivotTab: {
    height: '28px',
    padding: '4px 8px',
    borderRadius: tokens.borderRadiusMedium,
    '& .fui-Tab__content': { color: tokens.colorNeutralForeground3, fontWeight: tokens.fontWeightRegular },
    '&[aria-selected="true"] .fui-Tab__content': { color: tokens.colorNeutralForeground1, fontWeight: tokens.fontWeightSemibold },
  },
  heading: { margin: 0, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: tokens.colorNeutralForeground1 },
  spacer: { flex: 1 },
  headerButton: { minWidth: '32px', color: tokens.colorNeutralForeground2 },
  favorite: { color: tokens.colorPaletteYellowForeground1 },
  reading: {
    flex: 1,
    minWidth: 0,
    minHeight: 0,
    display: 'flex',
    margin: '8px 8px 0 8px',
    [NARROW]: { margin: '8px 9px 0 8px' },
  },
  // Reading pane at the bottom: the list over the pane, both full width.
  stack: { display: 'contents' },
  stackBottom: { flex: 1, minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column' },
  listBottom: { width: 'auto', flex: '0 0 42%', marginRight: '8px' },
  listWide: { width: 'auto', flex: 1, marginRight: '8px' },
  readingBottom: { flex: 1, minHeight: 0, margin: '8px 8px 0 5px' },
  // The reading area above the draft-tab strip.
  readingColumn: { flex: 1, minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column' },
  readingInner: { flex: 1, minWidth: 0, minHeight: 0, display: 'flex' },
  error: { margin: tokens.spacingHorizontalS },
  multi: { flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center', color: tokens.colorNeutralForeground3 },
});

interface ListState {
  /** The folder (or search) the items belong to. */
  folder: string;
  items: ListMessage[];
  next?: string;
  loading: boolean;
  error?: string;
}

type Pivot = 'focused' | 'other';

/** A conversation's messages as loaded for its row's children and the reading pane. */
interface ThreadState {
  items?: MessageSummary[];
  error?: string;
}

type CategoryDialog = { kind: 'new'; ids: string[]; rows: boolean } | { kind: 'manage' } | null;

function toRows(page: Collection<ConversationSummary>): Collection<ListMessage> {
  return { value: page.value.map(rowFromConversation), '@odata.nextLink': page['@odata.nextLink'] };
}

interface ComposeState {
  key: number;
  draftId?: string;
  initial?: Message;
  focus?: 'to' | 'body';
}

/** A key event typed into a field, the editor or a popup: not a shortcut. */
function inField(e: KeyboardEvent): boolean {
  const t = e.target as HTMLElement | null;
  if (!t || !t.closest) return false;
  return !!t.closest('input, textarea, select, [contenteditable="true"], [contenteditable=""], [role="dialog"], [role="menu"], [role="combobox"]');
}

export function MailView({ user, theme }: { user: User; theme: ThemeName }) {
  const styles = useStyles();
  const api = useApi();
  const mailApi = useMemo(() => new MailApi(api), [api]);
  const navigate = useNavigate();
  const location = useLocation();
  const params = useParams();
  const narrow = useNarrow();
  const route = useMemo(() => (params.id !== undefined ? { id: params.id } : { wellKnown: params.wellKnown ?? 'inbox' }), [params.id, params.wellKnown]);
  const folderKey = route.id ?? route.wellKnown ?? 'inbox';
  const base = route.id !== undefined ? `/folder/${encodeURIComponent(route.id)}` : `/${route.wellKnown}`;
  const rest = params['*'] ?? '';
  const selectedId = rest.startsWith('id/') ? decodeURIComponent(rest.slice(3)) : undefined;

  const local = useLocalPrefs();
  // A search shown instead of the folder's list (the URL's `?search=`).
  const search = searchFromUrl(location.search);
  const searchKey = search ? `${search.scope}:${search.scope !== 'all' ? folderKey : ''}:${search.query}` : '';
  const highlight = useMemo(() => (search ? highlightTerms(search.query) : undefined), [searchKey]);

  const [known, setKnown] = useState<MailFolder[]>([]);
  const remember = useCallback((list: MailFolder[]) => setKnown((k) => [...k.filter((f) => !list.some((n) => n.id === f.id)), ...list]), []);
  const current = known.find((f) => matchesRoute(f, route));
  const isInbox = !search && (current?.wellKnownName ?? route.wellKnown ?? '').toLowerCase() === 'inbox';
  const folderNames = useMemo(() => new Map(known.map((f) => [f.id, f.displayName])), [known]);
  const junkFolderId = known.find((f) => f.wellKnownName === 'junkemail')?.id;
  const inJunk = !search && (current?.wellKnownName ?? route.wellKnown) === 'junkemail';

  // Settings the view applies.
  const prefs = useMailViewPrefs();
  const showDeleted = local.showDeletedItems;
  const metrics = useMemo(() => rowMetrics(local.density, local.textSize), [local.density, local.textSize]);
  const [paneOverride, setPaneOverride] = useState<ReadingPanePosition | undefined>(undefined);
  const pane: ReadingPanePosition = paneOverride ?? prefs.readingPane;
  useEffect(() => setPaneOverride(undefined), [prefs.readingPane]);
  // The Sort menu: the order is remembered per folder; some columns list messages, whatever the view setting says.
  const wellKnown = (current?.wellKnownName ?? route.wellKnown ?? '').toLowerCase();
  const sortKey = `${user.mail}/${wellKnown || folderKey}`;
  const [sorts, setSorts] = useState<Record<string, Sort>>({});
  // A search folder lists messages (its results are not threaded by the server).
  const convView = local.conversationView && !search && wellKnown !== 'drafts' && !(current && isSearchFolder(current));
  const sort = useMemo(() => effectiveSort(sorts[sortKey] ?? loadSort(sortKey), wellKnown, convView), [sorts, sortKey, wellKnown, convView]);
  const changeSort = useCallback(
    (s: Sort) => {
      saveSort(sortKey, s);
      setSorts((all) => ({ ...all, [sortKey]: s }));
    },
    [sortKey],
  );
  const convMode = convView && !needsMessages(sort.column);
  const grouping = useMemo<Grouping>(() => (search ? { column: 'date', pinned: false } : { column: sort.column, pinned: showsPinned(sort, wellKnown) }), [!search, sort, wellKnown]);
  const [headerWidth, setHeaderWidth] = useState(0);
  const headerObserver = useRef<ResizeObserver | null>(null);
  const headerRef = useCallback((el: HTMLDivElement | null) => {
    headerObserver.current?.disconnect();
    headerObserver.current = null;
    if (!el) return;
    setHeaderWidth(el.clientWidth);
    if (typeof ResizeObserver === 'undefined') return;
    headerObserver.current = new ResizeObserver(() => setHeaderWidth(el.clientWidth));
    headerObserver.current.observe(el);
  }, []);
  const convApi = useMemo(() => new ConversationApi(api), [api]);
  const { list: master } = useMasterCategories();

  // The folder pane: shown in the wide layout, folded away in the narrow one (the hamburger toggles it).
  const [navOpen, setNavOpen] = useState(() => !narrow && local.folderPaneOpen);
  useEffect(() => setNavOpen(!narrow && local.folderPaneOpen), [narrow, local.folderPaneOpen]);
  const toggleNav = useCallback(() => setNavOpen((o) => !o), []);

  const [favorites, setFavorites] = useState<string[]>(() => loadFavorites());
  const toggleFav = useCallback((ref: string) => {
    setFavorites((f) => {
      const next = toggleFavorite(f, ref);
      saveFavorites(next);
      return next;
    });
  }, []);

  const moveFav = useCallback((ref: string, dir: 'up' | 'down') => {
    setFavorites((f) => {
      const next = moveFavorite(f, ref, dir);
      saveFavorites(next);
      return next;
    });
  }, []);

  // Focused / Other: the Inbox's two views while Focused Inbox is on (Settings > Mail > Layout); the server classifies
  // each message at delivery (`ex_smtp::focused`) and the lists take `$filter=inferenceClassification eq '...'`.
  const [pivot, setPivot] = useState<Pivot>('focused');
  useEffect(() => setPivot('focused'), [folderKey]);
  const focusedTabs = isInbox && prefs.focusedInbox;
  const otherUnread = current?.unreadOtherItemCount ?? 0;
  const cls: InferenceClass | undefined = focusedTabs ? pivot : undefined;
  // The Filter menu: never remembered, another folder or Inbox view starts with all messages.
  const filterScope = `${folderKey}:${cls ?? ''}`;
  const [chosenFilter, setChosenFilter] = useState<{ scope: string; filter: ListFilter }>({ scope: filterScope, filter: 'all' });
  useEffect(() => setChosenFilter((c) => (c.scope === filterScope ? c : { scope: filterScope, filter: 'all' })), [filterScope]);
  const filter: ListFilter = !search && chosenFilter.scope === filterScope ? chosenFilter.filter : 'all';
  const changeFilter = useCallback((f: ListFilter) => setChosenFilter({ scope: filterScope, filter: f }), [filterScope]);
  const listKey = search ? `search:${searchKey}` : `${convMode ? 'c' : 'm'}:${filterScope}:${filter}:${sort.column}:${sort.desc}`;

  const [list, setList] = useState<ListState>({ folder: listKey, items: [], loading: true });
  const listRef = useRef(list);
  listRef.current = list;
  // Answers of an older request (another folder, or overtaken by a refresh) are dropped.
  const generation = useRef(0);
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const t = setInterval(() => setNow(new Date()), 60_000);
    return () => clearInterval(t);
  }, []);

  // Selecting keeps the search in the URL.
  const select = useCallback(
    (id: string | undefined) => navigate({ pathname: id ? `${base}/id/${encodeURIComponent(id)}` : base, search: location.search }, { replace: true }),
    [navigate, base, location.search],
  );

  /** The first page of what the list shows: the folder's conversations or messages, or the search's results. `keep`:
   * messages that stay in an Unread list although they are read now. */
  const firstPage = useCallback(
    (top: number, keep?: readonly string[]): Promise<Collection<ListMessage>> =>
      search
        ? mailApi.search(search.query, search.scope !== 'all' ? folderKey : undefined, Math.min(top, 200), search.scope === 'subfolders')
        : convMode
          ? convApi.conversations(folderKey, Math.min(top, 200), viewQuery(cls, filter, sort, keep)).then(toRows)
          : api.messages(folderKey, top, 0, viewQuery(cls, filter, sort, keep)),
    [api, mailApi, convApi, folderKey, searchKey, convMode, cls, filter, sort],
  );
  /** The page a next link names (null: none). */
  const followingPage = useCallback(
    (next: string | undefined): Promise<Collection<ListMessage>> | null => (convMode ? (api.nextPage<ConversationSummary>(next)?.then(toRows) ?? null) : api.nextPage<MessageSummary>(next)),
    [api, convMode],
  );

  // A new folder or search: its first page.
  useEffect(() => {
    const gen = ++generation.current;
    setList({ folder: listKey, items: [], loading: true });
    firstPage(search ? SEARCH_PAGE : PAGE).then(
      (page) => gen === generation.current && setList({ folder: listKey, items: page.value, next: page['@odata.nextLink'], loading: false }),
      (e: unknown) =>
        gen === generation.current &&
        setList({ folder: listKey, items: [], loading: false, error: e instanceof Error ? e.message : search ? 'The search could not be completed.' : 'The messages could not be loaded.' }),
    );
  }, [firstPage, listKey]);

  const loadMore = useCallback(() => {
    if (!list.next || list.loading) return;
    const gen = generation.current;
    setList((l) => ({ ...l, loading: true }));
    const p = followingPage(list.next);
    if (!p) return setList((l) => ({ ...l, loading: false, next: undefined }));
    p.then(
      (page) =>
        gen === generation.current &&
        setList((l) => {
          const seen = new Set(l.items.map((m) => m.id));
          return { ...l, items: [...l.items, ...page.value.filter((m) => !seen.has(m.id))], next: page['@odata.nextLink'], loading: false };
        }),
      () => gen === generation.current && setList((l) => ({ ...l, loading: false })),
    );
  }, [followingPage, list.next, list.loading]);

  // Reload what the list shows (live updates): the first page as large as what is loaded, older loaded rows kept.
  const refresh = useCallback(() => {
    const gen = ++generation.current;
    if (!search && !isPlain(filter, sort)) {
      // Another order or a filter: a row can have moved anywhere or left, so everything loaded is read again. A message
      // read under Unread stays until the filter is set again (the server leaves out the ones that left the folder).
      const loaded = listRef.current.items;
      const reload = async () => {
        let page = await firstPage(Math.min(200, Math.max(PAGE, loaded.length)), filter === 'unread' ? loaded.flatMap(rowMessageIds) : undefined);
        const rows = new Map(page.value.map((m) => [m.id, m]));
        while (rows.size < loaded.length && gen === generation.current) {
          const p = followingPage(page['@odata.nextLink']);
          if (!p) break;
          page = await p;
          for (const m of page.value) if (!rows.has(m.id)) rows.set(m.id, m);
        }
        if (gen === generation.current) setList((cur) => ({ ...cur, items: [...rows.values()], next: page['@odata.nextLink'], loading: false, error: undefined }));
      };
      reload().catch(() => undefined);
      return;
    }
    const top = Math.min(200, Math.max(search ? SEARCH_PAGE : PAGE, listRef.current.items.length));
    firstPage(top).then(
      (page) =>
        gen === generation.current &&
        setList((cur) => {
          const fresh = page.value;
          const oldest = fresh.length ? fresh[fresh.length - 1].receivedDateTime : '';
          const ids = new Set(fresh.map((m) => m.id));
          const tail = page['@odata.nextLink'] ? cur.items.filter((m) => !ids.has(m.id) && m.receivedDateTime < oldest) : [];
          return { ...cur, items: [...fresh, ...tail], next: tail.length ? cur.next : page['@odata.nextLink'], loading: false, error: undefined };
        }),
      () => undefined,
    );
  }, [firstPage, followingPage, filter, sort, !search]);

  // Conversations: their messages (all folders) for the expanded rows and the reading pane.
  const [threads, setThreads] = useState<Record<string, ThreadState>>({});
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  useEffect(() => {
    setThreads({});
    setExpanded(new Set());
  }, [listKey]);
  const loadThread = useCallback(
    (conv: string) => {
      convApi.thread(conv, current?.id ?? folderKey, showDeleted).then(
        (items) => setThreads((t) => ({ ...t, [conv]: { items } })),
        (e: unknown) => setThreads((t) => ({ ...t, [conv]: { ...t[conv], error: e instanceof Error ? e.message : 'The conversation could not be opened.' } })),
      );
    },
    [convApi, current?.id, folderKey, showDeleted],
  );

  const items = list.folder === listKey ? list.items : [];
  const threadItems = useMemo(() => Object.fromEntries(Object.entries(threads).map(([k, v]) => [k, v.items])), [threads]);
  // The row of the open message (in conversation view: the conversation it belongs to).
  const summary = convMode ? rowOf(items, threadItems, selectedId) : items.find((m) => m.id === selectedId);
  // A conversation of one message opens in the plain reading pane; the cards are for threads.
  const openConv = convMode && summary?.conversation && (summary.conversation.globalMessageCount > 1 || summary.conversation.messageCount > 1) ? summary.conversation.id : undefined;
  const order = useMemo(() => items.map((m) => m.id), [items]);

  // Threads in use: the open conversation's and the expanded rows'.
  const wanted = useMemo(() => {
    const w = new Set<string>();
    if (openConv) w.add(openConv);
    for (const id of expanded) {
      const c = items.find((m) => m.id === id)?.conversation?.id;
      if (c) w.add(c);
    }
    return w;
  }, [openConv, expanded, items]);
  useEffect(() => {
    for (const c of wanted) if (!threads[c]) loadThread(c);
  }, [wanted, threads, loadThread]);
  // After a change: the threads in use load again, the others are dropped (loaded again when next used).
  const reloadThreads = useCallback(() => {
    setThreads((t) => {
      const kept = Object.fromEntries(Object.entries(t).filter(([k]) => wanted.has(k)));
      return Object.keys(kept).length === Object.keys(t).length ? t : kept;
    });
    wanted.forEach((c) => loadThread(c));
  }, [wanted, loadThread]);

  useDebouncedLiveEvents((folders) => {
    // Search results can come from any folder; a conversation's messages too.
    const id = current?.id ?? list.items[0]?.parentFolderId;
    if (search || convMode || folders === 'all' || id === undefined || folders.has(id)) refresh();
    if (convMode) reloadThreads();
  }, 200);

  const expandedMap = useMemo(() => {
    const m = new Map<string, MessageSummary[]>();
    for (const id of expanded) {
      const c = items.find((r) => r.id === id)?.conversation?.id;
      const t = c ? threads[c]?.items : undefined;
      if (t) m.set(id, t);
    }
    return m;
  }, [expanded, items, threads]);
  const toggleExpand = useCallback((m: ListMessage) => {
    setExpanded((e) => {
      const n = new Set(e);
      if (!n.delete(m.id)) n.add(m.id);
      return n;
    });
  }, []);

  // Multi-select (selection.ts): cleared with another folder or search, pruned when messages leave the list.
  const [sel, setSel] = useState<Selection>(EMPTY);
  useEffect(() => setSel(EMPTY), [listKey]);
  useEffect(() => setSel((s) => prune(s, order)), [order]);
  // A message chosen under an expanded conversation stands for itself: the commands act on it alone.
  const [picked, setPicked] = useState<string | undefined>(undefined);
  const childId = convMode && picked !== undefined && picked === selectedId ? picked : undefined;
  const childMsg = useMemo(
    () => (childId ? Object.values(threads).flatMap((t) => t.items ?? []).find((m) => m.id === childId) : undefined),
    [childId, threads],
  );
  const selIds = useMemo(() => (childId ? [childId] : selectedIds(sel, summary?.id ?? selectedId)), [childId, sel, selectedId, summary?.id]);
  const selMessages = useMemo(() => (childId ? (childMsg ? [childMsg] : []) : items.filter((m) => selIds.includes(m.id))), [childId, childMsg, items, selIds]);
  const dropFromThreads = useCallback((ids: readonly string[]) => {
    const gone = new Set(ids);
    setThreads((t) => {
      if (!Object.values(t).some((v) => v.items?.some((m) => gone.has(m.id)))) return t;
      return Object.fromEntries(Object.entries(t).map(([k, v]) => [k, v.items ? { ...v, items: v.items.filter((m) => !gone.has(m.id)) } : v]));
    });
  }, []);

  /** The messages a change of these rows goes to: a conversation row's messages in the folder (a flag: the newest
   * only, as Outlook flags a conversation's latest message). */
  const targets = useCallback(
    (ids: string[], patch?: MessagePatch) => {
      if (!convMode) return ids;
      if (patch?.flag?.flagStatus === 'flagged' || patch?.flag?.flagStatus === 'complete' || patch?.isPinned !== undefined) return ids;
      return expandIds(listRef.current.items, ids);
    },
    [convMode],
  );
  const patchThreads = useCallback((ids: string[], patch: MessagePatch) => {
    const set = new Set(ids);
    setThreads((t) => {
      let changed = false;
      const out: Record<string, ThreadState> = {};
      for (const [k, v] of Object.entries(t)) {
        if (v.items?.some((m) => set.has(m.id))) {
          changed = true;
          out[k] = { ...v, items: patchThread(v.items, set, patch) };
        } else out[k] = v;
      }
      return changed ? out : t;
    });
  }, []);
  const updateMany = useCallback(
    (ids: string[], patch: MessagePatch) => {
      if (childId && ids.length === 1 && ids[0] === childId) {
        // One message of a conversation: its row's state comes from the server.
        patchThreads(ids, patch);
        void api.updateMessage(childId, patch).then(refresh, refresh);
        return;
      }
      const all = targets(ids, patch);
      setList((l) => ({ ...l, items: ids.reduce((acc, id) => applyPatch(acc, id, patch), l.items) }));
      patchThreads(all, patch);
      // A pin changes the order of the list: the server's order is read again.
      void forEachLimited(all, BULK_CONCURRENCY, (id) => api.updateMessage(id, patch)).then((failed) => (failed.length > 0 || patch.isPinned !== undefined) && refresh());
    },
    [api, refresh, targets, patchThreads, childId],
  );
  const update = useCallback((id: string, patch: MessagePatch) => updateMany([id], patch), [updateMany]);

  // Delete, Move, Archive and Report junk take the rows out of the list and select the next one (a conversation row:
  // all of its messages in the folder).
  const takeOut = useCallback(
    (ids: string[], call: (id: string) => Promise<unknown>) => {
      if (ids.length === 0) return;
      if (childId && ids.length === 1 && ids[0] === childId) {
        // One message of a conversation: the conversation stays open (unless that was its message in this folder).
        const row = summary;
        setPicked(undefined);
        select(row && row.id !== childId ? row.id : undefined);
        dropFromThreads(ids);
        void call(childId).then(
          () => {
            refresh();
            reloadThreads();
          },
          refresh,
        );
        return;
      }
      const all = targets(ids);
      const gone = new Set(ids);
      if (selectedId !== undefined && gone.has(selectedId)) {
        const rest = listRef.current.items.filter((m) => !gone.has(m.id) || m.id === selectedId);
        select(ids.length === 1 ? selectionAfterRemoval(rest, selectedId, prefs.afterMoveOrDelete) : undefined);
      }
      setList((l) => ({ ...l, items: l.items.filter((m) => !gone.has(m.id)) }));
      setSel(EMPTY);
      void forEachLimited(all, BULK_CONCURRENCY, call).then((failed) => failed.length > 0 && refresh());
    },
    [refresh, select, selectedId, targets, childId, summary, dropFromThreads, reloadThreads, prefs.afterMoveOrDelete],
  );
  const removeMany = useCallback((ids: string[]) => takeOut(ids, (id) => api.deleteMessage(id)), [api, takeOut]);
  const moveMany = useCallback(
    (ids: string[], dest: string) => {
      // A search over all folders still shows a moved message: it is reloaded instead of taken out.
      if (search?.scope === 'all') {
        void forEachLimited(targets(ids), BULK_CONCURRENCY, (id) => api.moveMessage(id, dest)).then(() => refresh());
        return;
      }
      takeOut(ids, (id) => api.moveMessage(id, dest));
    },
    [api, takeOut, refresh, searchKey, targets],
  );
  const archiveMany = useCallback((ids: string[]) => moveMany(ids, 'archive'), [moveMany]);
  const remove = useCallback((id: string) => removeMany([id]), [removeMany]);
  const toggleRead = useCallback((ms: MessageSummary[]) => updateMany(ms.map((m) => m.id), { isRead: ms.some((m) => !m.isRead) }), [updateMany]);

  // Report junk / Not junk: EWS MarkAsJunk moves the message to Junk Email (or the Inbox) and changes the lists.
  const junkMany = useCallback((ids: string[], junk: boolean) => takeOut(ids, (id) => (junk ? convApi.markAsJunk(id) : convApi.markAsNotJunk(id))), [takeOut, convApi]);

  // Move to Focused / Other, or "Always move to ..." the sender (the server also moves the sender's Inbox messages).
  const classifyMany = useCallback(
    (ids: string[], other: boolean, always: boolean) => {
      const to: InferenceClass = other ? 'other' : 'focused';
      const senders = [...new Set(ids.map((id) => listRef.current.items.find((r) => r.id === id)?.from?.emailAddress.address).filter((a): a is string => !!a))];
      let overrides: Promise<unknown> | undefined;
      takeOut(ids, (id) => (always && senders.length > 0 ? (overrides ??= Promise.all(senders.map((a) => api.setClassificationOverride(a, to)))) : api.updateMessage(id, { inferenceClassification: to })));
    },
    [takeOut, api],
  );

  // Categories: a toggle adds the category to all the rows' messages unless they all have it (then it goes).
  const categorizeMany = useCallback(
    (ids: string[], name: string, on: boolean) => {
      const rows = listRef.current.items;
      for (const id of ids) {
        const row = rows.find((r) => r.id === id);
        const own = row?.categories ?? Object.values(threads).flatMap((t) => t.items ?? []).find((m) => m.id === id)?.categories;
        const categories = withCategory(own, name, on);
        if (row) updateMany([id], { categories });
        else update(id, { categories });
      }
    },
    [threads, update, updateMany],
  );
  const clearCategories = useCallback((ids: string[]) => updateMany(ids, { categories: [] }), [updateMany]);
  const [catDialog, setCatDialog] = useState<CategoryDialog>(null);

  const print = useCallback(
    (m: MessageSummary | Message) => {
      const full = 'body' in m ? Promise.resolve(m) : api.message(m.id);
      full.then((x) => printMessage(x, FONT_FAMILY)).catch(() => undefined);
    },
    [api],
  );
  const toggleFlag = useCallback(
    (ms: MessageSummary[]) => updateMany(ms.map((m) => m.id), { flag: { flagStatus: ms.some((m) => m.flag.flagStatus !== 'flagged') ? 'flagged' : 'notFlagged' } }),
    [updateMany],
  );

  const completeMany = useCallback(
    (ms: MessageSummary[]) => updateMany(ms.map((m) => m.id), { flag: { flagStatus: 'complete' } }),
    [updateMany],
  );
  const togglePin = useCallback((ms: MessageSummary[]) => updateMany(ms.map((m) => m.id), { isPinned: ms.some((m) => m.isPinned !== true) }), [updateMany]);

  // Ignore (Exchange ApplyConversationAction AlwaysDelete): M365's confirmation first, then the conversation's messages leave
  // the list; "Stop ignoring" (Deleted Items) puts them back in the Inbox.
  const [ignoring, setIgnoring] = useState<MessageSummary[] | null>(null);
  const ignoreConversation = useCallback(
    (ms: MessageSummary[]) => {
      // One call per conversation however many of its rows or messages are selected.
      const byId = new Map(ms.map((m) => [m.id, m.conversationId]));
      const done = new Set<string>();
      takeOut([...byId.keys()], (id) => {
        const c = byId.get(id);
        if (c === undefined || done.has(c)) return Promise.resolve();
        done.add(c);
        return convApi.ignore(c, true);
      });
    },
    [takeOut, convApi],
  );
  const stopIgnoring = useCallback(
    (ms: MessageSummary[]) => void Promise.all([...new Set(ms.map((m) => m.conversationId))].map((c) => convApi.ignore(c, false))).then(refresh, refresh),
    [convApi, refresh],
  );

  // Copy, Rules, Block, Download, Find related and View (messageExtras.tsx).
  const { extras: baseExtras, ui: extrasUi } = useMessageExtras({ refresh });
  const settingsCtx = useSettings();
  const reading = useReadingView();

  // Writing: the form replaces the reading pane (a draft chosen in the list opens in it too).
  const composeApi = useMemo(() => new ComposeApi(api), [api]);
  const [compose, setCompose] = useState<ComposeState | null>(null);
  const [controller, setController] = useState<ComposeController | null>(null);
  const [answerError, setAnswerError] = useState<string>();
  const composeKey = useRef(0);
  const draftOpen = !compose && summary?.isDraft === true && sel.checked.size <= 1;
  const writing = compose !== null || draftOpen;
  // Draft tabs (§2.7): the drafts being written besides the one shown. Leaving a form (another message, folder or new
  // mail) parks its draft as a tab (it is saved when the form closes); a tab brings it back; closing a tab keeps the
  // draft in Drafts.
  const [parked, setParked] = useState<DraftTab[]>([]);
  const activeDraft = useRef<DraftTab>({ id: '', subject: '' });
  const [activeTab, setActiveTab] = useState<DraftTab | null>(null);
  const setActive = useCallback((t: Partial<DraftTab>) => {
    activeDraft.current = { ...activeDraft.current, ...t };
    setActiveTab(activeDraft.current.id ? { ...activeDraft.current } : null);
  }, []);
  const startCompose = useCallback(
    (next: ComposeState) => {
      // The form shown (if it has a draft) becomes a tab; the next one starts without an id until it is saved.
      const cur = activeDraft.current;
      if (cur.id) setParked((p) => [...p.filter((t) => t.id !== cur.id), { ...cur }]);
      activeDraft.current = { id: next.draftId ?? '', subject: next.initial?.subject ?? '' };
      setActiveTab(next.draftId ? { ...activeDraft.current } : null);
      setParked((p) => p.filter((t) => t.id !== next.draftId));
      setCompose(next);
    },
    [],
  );
  /** Leaves the form shown: its draft stays as a tab. */
  const leaveCompose = useCallback(() => {
    const cur = activeDraft.current;
    if (cur.id) setParked((p) => [...p.filter((t) => t.id !== cur.id), { ...cur }]);
    activeDraft.current = { id: '', subject: '' };
    setActiveTab(null);
    setCompose(null);
  }, []);
  useEffect(() => leaveCompose(), [folderKey, leaveCompose]);
  // A draft chosen in the Drafts list is written in the form like any other: it gets its tab (Outlook shows a "Draft:
  // subject" tab for every message being written).
  const listDraftId = draftOpen ? selectedId : undefined;
  const listDraftSubject = draftOpen ? summary?.subject : undefined;
  useEffect(() => {
    if (!listDraftId) return;
    setParked((p) => p.filter((t) => t.id !== listDraftId));
    setActive({ id: listDraftId, subject: activeDraft.current.id === listDraftId ? activeDraft.current.subject : (listDraftSubject ?? '') });
  }, [listDraftId, setActive]); // eslint-disable-line react-hooks/exhaustive-deps
  const newMail = useCallback(() => startCompose({ key: ++composeKey.current, focus: 'to' }), [startCompose]);
  const answer = useCallback(
    (id: string, kind: AnswerKind) => {
      setAnswerError(undefined);
      composeApi.answer(id, kind).then(
        (m) => startCompose({ key: ++composeKey.current, draftId: m.id, initial: m, focus: kind === 'forward' ? 'to' : 'body' }),
        (e: unknown) => setAnswerError(e instanceof Error ? e.message : 'The answer could not be created.'),
      );
    },
    [composeApi, startCompose],
  );
  const closeCompose = useCallback(
    (why: string) => {
      if (compose === null && why !== 'closed') select(undefined); // a draft of the list was sent or discarded
      // Sent, discarded or popped out: its tab goes too.
      activeDraft.current = { id: '', subject: '' };
      setActiveTab(null);
      setCompose(null);
    },
    [compose, select],
  );
  const openTab = useCallback((t: DraftTab) => startCompose({ key: ++composeKey.current, draftId: t.id, focus: 'body' }), [startCompose]);
  // People's Email / Share as vCard hand a new draft over by id.
  useEffect(() => {
    const id = takePendingDraft();
    if (id) startCompose({ key: ++composeKey.current, draftId: id, focus: 'body' });
  }, [startCompose]);
  const closeTab = useCallback(
    (t: DraftTab) => {
      if (activeDraft.current.id === t.id) {
        activeDraft.current = { id: '', subject: '' };
        setActiveTab(null);
        // A draft chosen in the list stays chosen otherwise: closing its tab closes its form.
        if (compose === null && selectedId === t.id) select(undefined);
        setCompose(null);
      } else setParked((p) => p.filter((x) => x.id !== t.id));
    },
    [compose, selectedId, select],
  );
  const draftTabs = useMemo(() => (activeTab ? [...parked.filter((t) => t.id !== activeTab.id), activeTab] : parked), [parked, activeTab]);
  const chooseMessage = useCallback(
    (id: string | undefined) => {
      leaveCompose();
      setSel(EMPTY);
      select(id);
    },
    [select, leaveCompose],
  );

  // Clicks with Ctrl / Shift and the rows' round checks.
  const applyClick = useCallback(
    (r: { checked: ReadonlySet<string>; anchor?: string; open: string | undefined }) => {
      setSel({ checked: r.checked, anchor: r.anchor });
      setPicked(undefined);
      leaveCompose();
      if (r.open !== selectedId) select(r.open);
    },
    [select, selectedId, leaveCompose],
  );
  const clickRow = useCallback(
    (id: string, mods: Mods) => {
      if (mods.shift) applyClick(rangeClick(sel, selectedId, order, id, mods.ctrl));
      else if (mods.ctrl) applyClick(toggleClick(sel, selectedId, id));
      else {
        const r = plainClick(id);
        setSel({ checked: r.checked, anchor: r.anchor });
        chooseMessage(id);
      }
    },
    [applyClick, chooseMessage, order, sel, selectedId],
  );
  const toggleCheck = useCallback((id: string) => applyClick(toggleClick(sel, selectedId, id)), [applyClick, sel, selectedId]);
  const checkAll = useCallback(() => {
    const next = selectAll(sel, order);
    setSel(next);
    leaveCompose();
    if (next.checked.size > 1 && selectedId) select(undefined);
  }, [order, sel, select, selectedId, leaveCompose]);
  const clearChecks = useCallback(() => setSel(EMPTY), []);
  const dragOf = useCallback((id: string) => dragIds(sel, selectedId, id), [sel, selectedId]);

  // The rows' context menu: for the selection when the row is part of it, else for that row.
  const [menu, setMenu] = useState<{ id: string; x: number; y: number } | null>(null);
  const openMenu = useCallback((id: string, x: number, y: number) => setMenu({ id, x, y }), []);
  const menuMessages = useMemo(() => {
    if (!menu) return [];
    const ids = selIds.includes(menu.id) ? selIds : [menu.id];
    return items.filter((m) => ids.includes(m.id));
  }, [menu, selIds, items]);

  // The writing and action shortcuts (Outlook scheme, shortcuts.ts): not while typing in a field or a popup is open, and
  // not when Settings > General > Accessibility turned them off.
  const [help, setHelp] = useState(false);
  const undoRun = useRef<() => void>(() => undefined);
  const keys = useRef({ newMail, answer, summary, writing, selMessages, archiveMany, updateMany, removeMany, toggleFlag, completeMany, togglePin, inDeleted: current?.wellKnownName === 'deleteditems', on: prefs.keyboardShortcuts !== 'off' });
  keys.current = { newMail, answer, summary, writing, selMessages, archiveMany, updateMany, removeMany, toggleFlag, completeMany, togglePin, inDeleted: current?.wellKnownName === 'deleteditems', on: prefs.keyboardShortcuts !== 'off' };
  const ignoreKey = useRef<(ms: MessageSummary[]) => void>(() => undefined);
  ignoreKey.current = (ms) => {
    const gone = keys.current.inDeleted && ms.some((m) => m.isIgnored === true);
    if (gone) stopIgnoring(ms.filter((m) => m.isIgnored === true));
    else if (ms.length > 0 && ms.every((m) => !m.isDraft)) setIgnoring(ms);
  };
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if (e.defaultPrevented || inField(e)) return;
      const k = keys.current;
      if (!k.on) return;
      const action = mailShortcut(e);
      if (!action) return;
      const sm = k.selMessages;
      const m = k.summary;
      const run = (f: () => void) => {
        e.preventDefault();
        f();
      };
      switch (action) {
        case 'help':
          return run(() => setHelp(true));
        case 'new':
          return run(k.newMail);
        case 'undo':
          return k.writing ? undefined : run(() => undoRun.current());
        case 'reply':
        case 'replyAll':
        case 'forward':
          if (m && !m.isDraft && !k.writing) run(() => k.answer(m.id, action));
          return;
        default:
      }
      if (k.writing || sm.length === 0) return;
      const ids = sm.map((x) => x.id);
      switch (action) {
        case 'archive':
          return run(() => k.archiveMany(ids));
        case 'delete':
          return run(() => k.removeMany(ids));
        case 'read':
          return run(() => k.updateMany(ids, { isRead: true }));
        case 'unread':
          return run(() => k.updateMany(ids, { isRead: false }));
        case 'flag':
          return run(() => k.toggleFlag(sm));
        case 'complete':
          return run(() => k.completeMany(sm));
        case 'pin':
          return run(() => k.togglePin(sm));
        case 'ignore':
          return run(() => ignoreKey.current(sm));
        default:
      }
    };
    document.addEventListener('keydown', on);
    return () => document.removeEventListener('keydown', on);
  }, []);

  // Opening a message marks it read as Settings > Message handling says (at once, after some seconds, or never), once
  // per selection so that Ctrl+U on the open message sticks. In conversation view the conversation's unread messages
  // in the folder are marked.
  const markedFor = useRef<string | undefined>(undefined);
  const summaryRef = useRef(summary);
  summaryRef.current = childMsg ?? summary;
  const delay = markReadDelay(prefs);
  const haveSummary = summary !== undefined;
  useEffect(() => {
    const s = summaryRef.current;
    // Not before Message handling is known (a user who chose "never" must not get it marked by the default).
    if (!prefs.loaded || !selectedId || !s || markedFor.current === selectedId) return;
    markedFor.current = selectedId;
    if (s.isRead || delay === null) return;
    const mark = () => {
      const cur = summaryRef.current;
      if (cur && !cur.isRead) update(cur.id, { isRead: true });
    };
    if (delay === 0) {
      mark();
      return;
    }
    const t = setTimeout(mark, delay * 1000);
    return () => {
      clearTimeout(t);
      if (markedFor.current === selectedId) markedFor.current = undefined;
    };
  }, [selectedId, haveSummary, delay, update, prefs.loaded]);

  const moveTargets = useMemo(() => sortFolders(known.filter((f) => f.parentFolderId === known.find((k) => k.wellKnownName === 'inbox')?.parentFolderId)), [known]);
  const ref = current ? favoriteRef(current) : undefined;
  const isFavorite = ref !== undefined && favorites.includes(ref);

  const dropOnFolder = useCallback(
    (f: MailFolder, ids: string[]) => {
      const moving = ids.filter((id) => items.find((m) => m.id === id)?.parentFolderId !== f.id);
      moveMany(moving, f.id);
    },
    [items, moveMany],
  );
  const folderGone = useCallback(
    (f: MailFolder) => {
      if (current && current.id === f.id) navigate('/inbox');
    },
    [current, navigate],
  );
  const exitSearch = useCallback(() => navigate({ pathname: folderPathOf(location.pathname), search: '' }), [navigate, location.pathname]);

  // Narrow, or the reading pane hidden: one column; an open message replaces the list.
  const single = (narrow || pane === 'off') && (selectedId !== undefined || compose !== null);
  const bottom = !narrow && pane === 'bottom';

  /** Cards (or the one message of a conversation) leaving the folder: the open one gives way to another card of the
   * conversation, else the conversation's row leaves the list. */
  const leaveCards = useCallback(
    (ids: string[], call: (id: string) => Promise<unknown>) => {
      const gone = new Set(ids);
      const rest = (openConv ? threads[openConv]?.items ?? [] : []).filter((m) => !gone.has(m.id));
      if (rest.length === 0 && summary && rowMessageIds(summary).every((id) => gone.has(id))) {
        takeOut([summary.id], call);
        return;
      }
      if (selectedId !== undefined && gone.has(selectedId)) {
        // Another card, one of this folder's first (its row stays the selected one).
        const own = summary ? rowMessageIds(summary) : [];
        select((rest.find((m) => own.includes(m.id)) ?? rest[0])?.id ?? summary?.id);
      }
      dropFromThreads(ids);
      void forEachLimited(ids, BULK_CONCURRENCY, call).then(() => {
        refresh();
        reloadThreads();
      });
    },
    [openConv, threads, summary, takeOut, selectedId, select, dropFromThreads, refresh, reloadThreads],
  );

  // Sweep, Quick steps, the Flag submenu and Create rule (automation/useAutomation.tsx), carried on `extras`.
  const { extras, ui: automationUi } = useAutomation({ extras: baseExtras, folder: current, folders: moveTargets, updateMany, removeMany, moveMany, categorizeMany, answer, refresh, selected: selMessages });

  // The reading pane's and the cards' "More actions".
  const cardActions = useMemo<MessageActions>(
    () => ({
      onAnswer: answer,
      onDelete: (ids) => (convMode ? leaveCards(ids, (id) => api.deleteMessage(id)) : removeMany(ids)),
      onUpdate: (id, patch) => (convMode ? (patchThreads([id], patch), api.updateMessage(id, patch).catch(() => undefined).then(() => refresh())) : update(id, patch)),
      onCategorize: (ids, name, on) => {
        for (const id of ids) {
          const own = convMode ? Object.values(threads).flatMap((t) => t.items ?? []).find((m) => m.id === id)?.categories : items.find((m) => m.id === id)?.categories;
          const categories = withCategory(own, name, on);
          if (convMode) {
            patchThreads([id], { categories });
            void api.updateMessage(id, { categories }).then(() => refresh(), () => undefined);
          } else update(id, { categories });
        }
      },
      onClearCategories: (ids) => {
        if (!convMode) return clearCategories(ids);
        patchThreads(ids, { categories: [] });
        void forEachLimited(ids, BULK_CONCURRENCY, (id) => api.updateMessage(id, { categories: [] })).then(() => refresh());
      },
      onNewCategory: (ids) => setCatDialog({ kind: 'new', ids, rows: !convMode }),
      onManageCategories: () => setCatDialog({ kind: 'manage' }),
      onJunk: (ids, junk) => (convMode ? leaveCards(ids, (id) => (junk ? convApi.markAsJunk(id) : convApi.markAsNotJunk(id))) : junkMany(ids, junk)),
      onPrint: print,
      extras,
      onClassify: focusedTabs
        ? (ids, other, always) => {
            if (!convMode) return classifyMany(ids, other, always);
            const to: InferenceClass = other ? 'other' : 'focused';
            const all = [...items, ...Object.values(threads).flatMap((t) => t.items ?? [])];
            const senders = [...new Set(ids.map((id) => all.find((m) => m.id === id)?.from?.emailAddress.address).filter((a): a is string => !!a))];
            let overrides: Promise<unknown> | undefined;
            leaveCards(ids, (id) => (always && senders.length > 0 ? (overrides ??= Promise.all(senders.map((a) => api.setClassificationOverride(a, to)))) : api.updateMessage(id, { inferenceClassification: to })));
          }
        : undefined,
    }),
    [focusedTabs, classifyMany, answer, items, convMode, removeMany, api, refresh, patchThreads, update, threads, clearCategories, junkMany, convApi, print, leaveCards, extras],
  );

  // Categorize of the ribbon: the master list with checks, then New / Clear / Manage.
  const categorizeEntries = useMemo<MenuEntry[]>(() => {
    const ids = selMessages.map((m) => m.id);
    return [
      ...categoryChecks(master, selMessages).map(({ category, checked }) => ({
        id: `cat-${category.id}`,
        label: category.displayName,
        icon: <TagIcon color={category.color} />,
        checked,
        onClick: () => categorizeMany(ids, category.displayName, !checked),
      })),
      { id: 'cat-new', label: 'New category', icon: <Add20Regular />, onClick: () => setCatDialog({ kind: 'new', ids, rows: true }) },
      { id: 'cat-clear', label: 'Clear categories', icon: <TagDismiss20Regular />, disabled: !selMessages.some((m) => (m.categories ?? []).length > 0), onClick: () => clearCategories(ids) },
      { id: 'cat-manage', label: 'Manage categories', icon: <TagMultiple20Regular />, onClick: () => setCatDialog({ kind: 'manage' }) },
    ];
  }, [master, selMessages, categorizeMany, clearCategories]);

  // Undo (365's Home > Undo): Delete / Move / Archive / Report junk go back to the folder the messages were in, Mark as
  // read / unread back to the old state.
  const undoStack = useUndo();
  undoRun.current = () => undoStack.undo(refresh, refresh);
  const originsOf = useCallback(
    (ids: string[]) => {
      const all = [...listRef.current.items, ...Object.values(threads).flatMap((t) => t.items ?? [])];
      return ids.flatMap((id) => {
        const m = all.find((x) => x.id === id);
        return m ? [{ id, folder: m.parentFolderId }] : [];
      });
    },
    [threads],
  );
  const moveBack = useCallback(
    (label: string, ids: string[]) => {
      const origins = originsOf(ids);
      if (origins.length > 0) undoStack.push({ label, run: () => Promise.all(origins.map((o) => api.moveMessage(o.id, o.folder))) });
    },
    [originsOf, undoStack.push, api],
  );
  const removeUndoable = useCallback((ids: string[]) => (moveBack('delete', ids), removeMany(ids)), [moveBack, removeMany]);
  const moveUndoable = useCallback((ids: string[], dest: string) => (moveBack('move', ids), moveMany(ids, dest)), [moveBack, moveMany]);
  const archiveUndoable = useCallback((ids: string[]) => (moveBack('archive', ids), archiveMany(ids)), [moveBack, archiveMany]);
  const junkUndoable = useCallback((ids: string[], junk: boolean) => (moveBack(junk ? 'report junk' : 'not junk', ids), junkMany(ids, junk)), [moveBack, junkMany]);
  const readUndoable = useCallback(
    (ms: MessageSummary[]) => {
      const to = ms.some((m) => !m.isRead);
      const old = ms.map((m) => ({ id: m.id, read: m.isRead }));
      undoStack.push({ label: to ? 'mark as read' : 'mark as unread', run: () => Promise.all(old.map((o) => api.updateMessage(o.id, { isRead: o.read }))) });
      toggleRead(ms);
    },
    [undoStack.push, api, toggleRead],
  );
  // The header action menu of a group (GroupHeaderMenu): the group's messages are all of its rows, so the pages that
  // still hold some of them are loaded first (the list is sorted by the grouping column: a group is contiguous).
  const GROUP_MAX = 5000;
  const loadGroup = useCallback(
    async (label: string): Promise<ListMessage[]> => {
      const gen = generation.current;
      const same = (m: ListMessage) => groupOf(m, now, grouping).toLowerCase() === label.toLowerCase();
      let rows = listRef.current.items;
      let next = listRef.current.next;
      while (next && rows.length < GROUP_MAX && rows.length > 0 && same(rows[rows.length - 1])) {
        const p = followingPage(next);
        if (!p) break;
        const page = await p;
        if (gen !== generation.current) break;
        next = page['@odata.nextLink'];
        const seen = new Set(rows.map((m) => m.id));
        rows = [...rows, ...page.value.filter((m) => !seen.has(m.id))];
        setList((l) => ({ ...l, items: rows, next }));
      }
      return rows.filter(same);
    },
    [followingPage, now, grouping],
  );
  const markGroupRead = useCallback(
    (ids: string[], read: boolean) => {
      const all = listRef.current.items;
      const old = ids.flatMap((id) => {
        const m = all.find((x) => x.id === id);
        return m ? [{ id, read: m.isRead }] : [];
      });
      undoStack.push({ label: read ? 'mark as read' : 'mark as unread', run: () => Promise.all(old.map((o) => api.updateMessage(o.id, { isRead: o.read }))) });
      updateMany(ids, { isRead: read });
    },
    [undoStack.push, api, updateMany],
  );
  const markAllRead = useCallback(() => {
    if (!current) return;
    if (!window.confirm(`Are you sure you want to mark all the items in ${current.displayName} as read?`)) return;
    void mailApi.markAllRead(current.id).then(refresh, refresh);
  }, [current, mailApi, refresh]);

  const layout = useMemo(
    () => ({
      readingPane: pane,
      onReadingPane: (p: ReadingPanePosition) => {
        setPaneOverride(p);
        new SettingsApi(api).updatePage('layout', { readingPanePosition: p }).then(invalidateMailViewPrefs, () => setPaneOverride(undefined));
      },
      conversationView: local.conversationView,
      onConversationView: (on: boolean) => saveLocalPrefs({ conversationView: on }),
    }),
    [pane, api, local.conversationView],
  );
  const folderOverlay = narrow && navOpen;
  const many = sel.checked.size > 1;
  const allState = selectAllState(sel, order);

  return (
    <div className={styles.root}>
      <MailRibbon
        navOpen={navOpen}
        onToggleNav={toggleNav}
        message={many ? undefined : (childMsg ?? summary)}
        selection={selMessages}
        moveTargets={moveTargets}
        onCreateFolder={async (name) => {
          try {
            const f = await mailApi.createFolder(name);
            remember([f]);
            return f;
          } catch {
            return undefined;
          }
        }}
        onClassify={focusedTabs ? classifyMany : undefined}
        onDelete={removeUndoable}
        onMove={moveUndoable}
        onArchive={archiveUndoable}
        inArchive={!search && current?.wellKnownName === 'archive'}
        onToggleRead={readUndoable}
        onToggleFlag={toggleFlag}
        onClearFlag={(ms) => updateMany(ms.map((m) => m.id), { flag: { flagStatus: 'notFlagged' } })}
        onComplete={completeMany}
        onTogglePin={togglePin}
        onNewMail={newMail}
        onNewEvent={() => {
          leaveMeetingPrefill({ subject: '', attendees: [] });
          navigate('/calendar');
        }}
        onAnswer={(m, kind) => answer(m.id, kind)}
        compose={writing ? controller : null}
        onJunk={junkUndoable}
        inJunk={inJunk}
        extras={extras}
        onIgnore={(ms, ignore) => (ignore ? setIgnoring(ms) : stopIgnoring(ms))}
        onPrint={print}
        onMarkAllRead={!search && current ? markAllRead : undefined}
        onMeeting={(m) => {
          leaveMeetingPrefill(meetingOf(m, user.mail));
          navigate('/calendar');
        }}
        undo={{ label: undoStack.label, run: () => undoStack.undo(refresh, refresh) }}
        onSettings={() => settingsCtx?.open()}
        viewOptions={{
          zoom: reading.zoom,
          onZoom: (zoom) => saveReadingView({ zoom }),
          light: reading.light,
          onLight: (light) => saveReadingView({ light }),
          density: local.density,
          onDensity: (density) => saveLocalPrefs({ density }),
          preview: local.messagePreview,
          onPreview: (messagePreview) => saveLocalPrefs({ messagePreview }),
        }}
        categorize={categorizeEntries}
        layout={layout}
        onShortcuts={() => setHelp(true)}
      />
      <div className={styles.panes}>
        <div
          className={mergeClasses(styles.folders, folderOverlay && styles.foldersOverlay)}
          role="region"
          aria-label="Navigation pane"
          style={navOpen ? undefined : { display: 'none' }}
        >
          <FolderPane
            user={user}
            route={route}
            favorites={favorites}
            onLoaded={remember}
            onChildrenLoaded={remember}
            onNavigate={() => narrow && setNavOpen(false)}
            onDropMessages={dropOnFolder}
            onToggleFavorite={toggleFav}
            onMoveFavorite={moveFav}
            onFolderGone={folderGone}
          />
        </div>
        <div className={bottom ? styles.stackBottom : styles.stack}>
        {!single && (
          <div
            className={mergeClasses(styles.list, !navOpen && styles.listNoFolders, bottom && styles.listBottom, !narrow && pane === 'off' && styles.listWide)}
            role="complementary"
            aria-label="Message list"
            data-reading-pane={pane}
          >
            <div className={styles.listHeader} ref={headerRef}>
              <Checkbox
                className={styles.selectAll}
                shape="circular"
                aria-label="Select all messages"
                checked={allState}
                disabled={items.length === 0}
                onChange={checkAll}
              />
              {search ? (
                <>
                  <Text size={400} weight="semibold" as="h2" className={styles.heading}>
                    All results
                  </Text>
                  <span className={styles.spacer} />
                  <Button appearance="subtle" icon={<ArrowLeft20Regular />} onClick={exitSearch}>
                    Exit search
                  </Button>
                </>
              ) : (
                <>
                  {focusedTabs ? (
                    <TabList className={styles.pivot} size="small" selectedValue={pivot} onTabSelect={(_, d) => { setPivot(d.value as Pivot); select(undefined); }} aria-label="Inbox views">
                      <Tab className={styles.pivotTab} value="focused">
                        Focused
                      </Tab>
                      <Tab className={styles.pivotTab} value="other" aria-label={otherUnread > 0 ? `Other, ${otherUnread} unread` : 'Other'}>
                        Other{otherUnread > 0 && <span className={styles.otherCount}> {otherUnread}</span>}
                      </Tab>
                    </TabList>
                  ) : (
                    <>
                      <Text size={400} weight="semibold" as="h2" className={styles.heading}>
                        {current?.displayName ?? ' '}
                      </Text>
                      {ref !== undefined && (
                        <Tooltip content={isFavorite ? 'Remove from Favorites' : 'Add to Favorites'} relationship="description">
                          <Button
                            appearance="transparent"
                            size="small"
                            aria-label="Favorite folder"
                            aria-pressed={isFavorite}
                            className={mergeClasses(styles.headerButton, isFavorite && styles.favorite)}
                            icon={isFavorite ? <Star20Filled /> : <Star20Regular />}
                            onClick={() => toggleFav(ref)}
                          />
                        </Tooltip>
                      )}
                    </>
                  )}
                  <span className={styles.spacer} />
                  <FilterButton filter={filter} onFilter={changeFilter} withLabel={pane !== 'right' && headerWidth >= FILTER_LABEL_WIDTH} />
                  <SortControls sort={sort} columns={columnsFor(wellKnown, convMode)} onSort={changeSort} wide={headerWidth >= SORT_LABEL_WIDTH} />
                </>
              )}
            </div>
            {isInbox && <FocusedBar folderKey={folderKey} unread={otherUnread} active={focusedTabs && pivot === 'focused'} onOpenOther={() => { setPivot('other'); select(undefined); }} />}
            {answerError && (
              <MessageBar intent="error" className={styles.error}>
                <MessageBarBody>{answerError}</MessageBarBody>
              </MessageBar>
            )}
            {list.error && (
              <MessageBar intent="error" className={styles.error}>
                <MessageBarBody>{list.error}</MessageBarBody>
              </MessageBar>
            )}
            <MessageList
              messages={items}
              selectedId={selectedId}
              checked={sel.checked}
              loading={list.loading && list.folder === listKey && items === list.items}
              hasMore={!!list.next && items === list.items}
              onLoadMore={loadMore}
              onSelect={chooseMessage}
              onClickRow={clickRow}
              onToggleCheck={toggleCheck}
              onSelectAll={checkAll}
              onClearChecks={clearChecks}
              onContextMenu={openMenu}
              dragIds={dragOf}
              onUpdate={update}
              onDelete={remove}
              onArchive={(id) => archiveUndoable([id])}
              now={now}
              grouping={grouping}
              headerMenu={(label, openAt, onOpenAtClose) => (
                <GroupHeaderMenu
                  label={label}
                  openAt={openAt}
                  onOpenAtClose={onOpenAtClose}
                  loadGroup={loadGroup}
                  moveTargets={moveTargets}
                  theme={theme}
                  onDelete={removeUndoable}
                  onMove={moveUndoable}
                  onCopy={(ids, f) => extras.onCopy(ids, f)}
                  onRead={markGroupRead}
                  onCategorize={categorizeMany}
                  onNewCategory={(ids) => setCatDialog({ kind: 'new', ids, rows: true })}
                  onManageCategories={() => setCatDialog({ kind: 'manage' })}
                  onCreateFolder={(name) => mailApi.createFolder(name)}
                />
              )}
              highlight={highlight}
              menuFor={menu?.id}
              emptyText={search ? 'No results found' : filter !== 'all' ? FILTERS[filter].empty : cls === 'other' ? 'Nothing in Other' : undefined}
              emptyDetail={search ? 'No results match your search criteria.' : FILTERS[filter].empty ? '' : undefined}
              metrics={metrics}
              expanded={expandedMap}
              onToggleExpand={toggleExpand}
              onSelectChild={(_, c) => {
                chooseMessage(c.id);
                setPicked(c.id);
              }}
              categories={master}
              folderNames={folderNames}
            />
            <MessageMenu
              at={menu}
              messages={menuMessages}
              moveTargets={moveTargets}
              currentFolder={search ? undefined : current}
              theme={theme}
              onClose={() => setMenu(null)}
              onAnswer={(m, kind) => answer(m.id, kind)}
              onDelete={removeUndoable}
              onArchive={archiveUndoable}
              onMove={moveUndoable}
              extras={extras}
              onRead={(ids, read) => updateMany(ids, { isRead: read })}
              onFlag={(ids, flagged) => updateMany(ids, { flag: { flagStatus: flagged ? 'flagged' : 'notFlagged' } })}
              onComplete={(ids, complete) => updateMany(ids, { flag: { flagStatus: complete ? 'complete' : 'notFlagged' } })}
              onPin={(ids, pin) => updateMany(ids, { isPinned: pin })}
              onIgnore={(ms, ignore) => (ignore ? setIgnoring(ms) : stopIgnoring(ms))}
              onCategorize={categorizeMany}
              onClearCategories={clearCategories}
              onNewCategory={(ids) => setCatDialog({ kind: 'new', ids, rows: true })}
              onManageCategories={() => setCatDialog({ kind: 'manage' })}
              onJunk={junkUndoable}
              onClassify={focusedTabs ? classifyMany : undefined}
              onCreateFolder={(name) => mailApi.createFolder(name)}
            />
          </div>
        )}
        {((!narrow && pane !== 'off') || single) && (
          <div className={mergeClasses(styles.reading, bottom && styles.readingBottom)}>
            <div className={styles.readingColumn}>
            <div className={styles.readingInner}>
            {writing ? (
              <Compose
                key={compose ? `c${compose.key}` : `d${selectedId}`}
                draftId={compose ? compose.draftId : selectedId}
                initial={compose?.initial}
                focus={compose?.focus}
                theme={theme}
                onClose={closeCompose}
                onController={setController}
                onDraftId={(id) => setActive({ id })}
                onSubject={(subject) => setActive({ subject })}
              />
            ) : many ? (
              <div className={styles.multi} role="status">
                <Text size={500}>{`${sel.checked.size} items selected`}</Text>
              </div>
            ) : openConv && summary ? (
              <ConversationPane
                thread={threads[openConv]?.items}
                error={threads[openConv]?.error}
                focusId={selectedId}
                folderNames={folderNames}
                folderId={summary.parentFolderId}
                junkFolderId={junkFolderId}
                theme={theme}
                actions={cardActions}
                now={now}
                nav={
                  single
                    ? {
                        onPrev: () => select(moveSelection(items, summary.id, -1)),
                        onNext: () => select(moveSelection(items, summary.id, 1)),
                        onClose: () => select(undefined),
                        hasPrev: items.findIndex((m) => m.id === summary.id) > 0,
                        hasNext: items.findIndex((m) => m.id === summary.id) < items.length - 1,
                      }
                    : undefined
                }
              />
            ) : (
            <ReadingPane
              summary={summary}
              selectedId={selectedId}
              theme={theme}
              onUpdate={update}
              onDelete={remove}
              onAnswer={answer}
              actions={cardActions}
              inJunk={inJunk}
              nav={
                single
                  ? {
                      onPrev: () => select(moveSelection(items, selectedId, -1)),
                      onNext: () => select(moveSelection(items, selectedId, 1)),
                      onClose: () => select(undefined),
                      hasPrev: items.findIndex((m) => m.id === selectedId) > 0,
                      hasNext: items.findIndex((m) => m.id === selectedId) < items.length - 1,
                    }
                  : undefined
              }
            />
            )}
            </div>
            <DraftTabs tabs={draftTabs} activeId={activeTab?.id} onSelect={openTab} onClose={closeTab} />
            </div>
          </div>
        )}
        </div>
      </div>
      <NewCategoryDialog
        open={catDialog?.kind === 'new'}
        onClose={() => setCatDialog(null)}
        onCreated={(name) => {
          if (catDialog?.kind === 'new') {
            if (catDialog.rows) categorizeMany(catDialog.ids, name, true);
            else cardActions.onCategorize(catDialog.ids, name, true);
          }
          setCatDialog(null);
        }}
      />
      {extrasUi}
      {automationUi}
      <ShortcutsDialog open={help} onClose={() => setHelp(false)} theme={theme} />
      <ManageCategoriesDialog open={catDialog?.kind === 'manage'} onClose={() => setCatDialog(null)} />
      <Dialog open={ignoring !== null} onOpenChange={(_, d) => !d.open && setIgnoring(null)}>
        <DialogSurface style={shellVars(theme)} data-testid="ignore-dialog">
          <DialogBody>
            <DialogTitle>{ignoring && ignoring.length > 1 ? 'Ignore conversations' : 'Ignore conversation'}</DialogTitle>
            <DialogContent>
              {ignoring && ignoring.length > 1
                ? 'Ignoring these conversations moves all of their messages, and every message that arrives in them later, to Deleted Items.'
                : 'Ignoring this conversation moves all of its messages, and every message that arrives in it later, to Deleted Items.'}
            </DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  if (ignoring) ignoreConversation(ignoring);
                  setIgnoring(null);
                }}
              >
                {ignoring && ignoring.length > 1 ? 'Ignore conversations' : 'Ignore conversation'}
              </Button>
              <Button onClick={() => setIgnoring(null)}>Cancel</Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </div>
  );
}
