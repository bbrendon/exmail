// The title-bar search of Mail (analysis/95-webmail.md §2.8): a combobox with the folder scope menu ("Current folder" /
// "Subfolders" / "Current mailbox") on its left, "Exit search" while a search is shown, and the "Search" button. Focused, it opens
// the "Search Suggestions" listbox: scope tabs (All, Mail, Events, People, Files), recent searches (history rows, kept in
// localStorage), people from GET /me/people, events from GET /me/events?$search and files (attachments by name, not
// OneDrive) from GET /me/attachments?$search. The "Search filters" button opens the filter panel (filters.ts). Enter or a
// suggestion runs the search: it goes into the URL (`?search=...&scope=...`), which MailView reads.

import { Avatar, Button, Checkbox, Field, Input, Select, Menu, MenuItem, MenuItemRadio, MenuList, MenuPopover, MenuTrigger, Tab, TabList, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ArrowLeft20Regular, Calendar20Regular, ChevronDown12Regular, Dismiss16Regular, DocumentRegular, Filter20Regular, History20Regular, Search20Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { useApi } from '../../api/context';
import { CalendarApi } from '../../calendar/api';
import type { CalendarEvent } from '../../calendar/types';
import { useShellSearch } from '../../shell/search';
import { PeopleApi, personAddress, type Person } from '../../people/api';
import { owa } from '../../theme';
import { addToHistory, loadHistory, matchingHistory, saveHistory } from './history';
import { NO_FILTERS, filterCount, filtersToQuery, queryToFilters, type ReadStatus, type SearchFilters } from './filters';
import { useMasterCategories } from '../categories/store';
import { MAX_QUERY, searchFromUrl, searchToUrl, type SearchScope } from './kql';

/** 365 scope menu strings (owa.consolidated.mail.runtime: "Current folder", "Subfolders", "All folders" `h12Gcb`; 365's default scope is all folders). */
const SCOPE_LABEL: Record<SearchScope, string> = { folder: 'Current folder', subfolders: 'Subfolders', all: 'All folders' };
const asScope = (v: string | undefined): SearchScope => (v === 'folder' || v === 'subfolders' ? v : 'all');

const LABEL = 'Search for email, meetings, files and more.';

const useStyles = makeStyles({
  addFilters: { alignSelf: 'flex-start', minWidth: 'auto' },
  root: { position: 'relative', width: '100%', minWidth: 0, display: 'flex', alignItems: 'center' },
  box: {
    flex: 1,
    minWidth: 0,
    height: '32px',
    display: 'flex',
    alignItems: 'center',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: owa('headerSearchBoxBackground'),
    color: owa('headerSearchBoxIcon'),
    boxSizing: 'border-box',
    padding: '0 4px',
    columnGap: '2px',
  },
  // Focused: OWA's 1px lines above and below (§2.8).
  boxFocused: { boxShadow: 'inset 0 1px 0 #666666, inset 0 -1px 0 #666666' },
  input: {
    flex: 1,
    minWidth: 0,
    height: '30px',
    border: 'none',
    outlineStyle: 'none',
    backgroundColor: 'transparent',
    color: tokens.colorNeutralForeground1,
    fontFamily: 'inherit',
    fontSize: tokens.fontSizeBase300,
    padding: '0 4px',
    '::placeholder': { color: owa('headerSearchBoxIcon') },
  },
  icon: { display: 'inline-flex', padding: '0 6px 0 6px', '& svg': { width: '16px', height: '16px' } },
  small: { minWidth: '24px', width: '24px', height: '24px', padding: 0, color: owa('headerSearchBoxIcon') },
  scope: { minWidth: 'auto', height: '24px', padding: '0 4px', fontWeight: tokens.fontWeightRegular, color: owa('headerSearchBoxIcon'), whiteSpace: 'nowrap' },
  dropdown: {
    position: 'absolute',
    top: '33px',
    left: 0,
    zIndex: 10,
    width: 'max(100%, min(896px, calc(100vw - 280px)))',
    boxSizing: 'border-box',
    padding: '8px 0',
    backgroundColor: tokens.colorNeutralBackground1,
    borderRadius: tokens.borderRadiusMedium,
    boxShadow: tokens.shadow16,
    color: tokens.colorNeutralForeground1,
  },
  tabs: { padding: '0 4px 6px 4px' },
  heading: { padding: '6px 16px 2px', fontSize: tokens.fontSizeBase200, fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground3 },
  option: {
    display: 'flex',
    alignItems: 'center',
    columnGap: '12px',
    height: '38px',
    padding: '0 16px',
    cursor: 'pointer',
    fontSize: tokens.fontSizeBase300,
    whiteSpace: 'nowrap',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
  },
  optionActive: { backgroundColor: tokens.colorNeutralBackground1Hover },
  secondary: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  panel: {
    position: 'absolute',
    top: '33px',
    right: 0,
    zIndex: 11,
    width: '600px',
    maxWidth: 'calc(100vw - 32px)',
    boxSizing: 'border-box',
    padding: '12px 16px',
    display: 'flex',
    flexDirection: 'column',
    rowGap: '8px',
    backgroundColor: tokens.colorNeutralBackground1,
    borderRadius: tokens.borderRadiusMedium,
    boxShadow: tokens.shadow16,
    color: tokens.colorNeutralForeground1,
  },
  panelTitle: { fontWeight: tokens.fontWeightSemibold, fontSize: tokens.fontSizeBase400 },
  panelField: { gridTemplateColumns: '110px 1fr' },
  panelRow: { display: 'flex', columnGap: '8px', '& > *': { flex: 1, minWidth: 0 } },
  panelButtons: { display: 'flex', justifyContent: 'flex-end', columnGap: '8px', paddingTop: '4px' },
  empty: { padding: '8px 16px', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
});

type Tab = 'all' | 'mail' | 'events' | 'people' | 'files';

/** A file found by name: an attachment of a message (GET /me/attachments). */
interface FoundFile {
  id: string;
  name: string;
  messageId: string;
  from: string;
  receivedDateTime: string;
}

type Suggestion =
  | { kind: 'history'; text: string }
  | { kind: 'person'; person: Person; address: string }
  | { kind: 'event'; event: CalendarEvent }
  | { kind: 'file'; file: FoundFile };

const SHOWN = 5;
/** In the All tab each of Events and Files adds at most this many rows (365 shows a few per group). */
const SHOWN_ALL = 3;

function whenOf(e: CalendarEvent): string {
  const d = new Date(e.start.dateTime);
  if (Number.isNaN(d.getTime())) return '';
  const day = d.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
  return e.isAllDay ? day : `${day}, ${d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })}`;
}

/** The path of the folder a mail path shows (without the open message). */
export function folderPathOf(pathname: string): string {
  return pathname.replace(/\/id\/[^/]*\/?$/, '') || '/inbox';
}

const labelOf = (k: Suggestion['kind']) => (k === 'person' ? 'People' : k === 'event' ? 'Events' : k === 'file' ? 'Files' : 'Recent searches');

export function MailSearchBox({ autoFocus, onBlur }: { autoFocus?: boolean; onBlur?: () => void }) {
  const styles = useStyles();
  const api = useApi();
  const people = useMemo(() => new PeopleApi(api), [api]);
  const location = useLocation();
  const navigate = useNavigate();
  const active = searchFromUrl(location.search);
  const [text, setText] = useState(active?.query ?? '');
  const [scope, setScope] = useState<SearchScope>(active?.scope ?? 'all');
  const [open, setOpen] = useState(false);
  const [focused, setFocused] = useState(false);
  const [tab, setTab] = useState<Tab>('all');
  const [history, setHistory] = useState<string[]>(() => loadHistory());
  const [found, setFound] = useState<Person[]>([]);
  const [cursor, setCursor] = useState(-1);
  const [events, setEvents] = useState<CalendarEvent[]>([]);
  const [files, setFiles] = useState<FoundFile[]>([]);
  const [panel, setPanel] = useState(false);
  const [draft, setDraft] = useState<SearchFilters>(NO_FILTERS);
  const [draftScope, setDraftScope] = useState<SearchScope>('all');
  // 365's "Add filters": the rows the user added to the panel (Flagged, Mentions, Categories; a set filter always shows).
  const [extra, setExtra] = useState({ flagged: false, mentions: false, categories: false });
  const master = useMasterCategories();
  const input = useRef<HTMLInputElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const calendar = useMemo(() => new CalendarApi(api), [api]);
  const shellSearch = useShellSearch();

  // The URL is the truth: another search, or Exit search elsewhere, updates the box.
  const activeKey = `${active?.query ?? ''}\u0000${active?.scope ?? ''}`;
  useEffect(() => {
    setText(active?.query ?? '');
    if (active) setScope(active.scope);
  }, [activeKey]);

  // People suggestions as you type (debounced).
  useEffect(() => {
    const q = text.trim();
    if (!open || !q || q.includes(':')) {
      setFound([]);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      people.search(q, 5).then(
        (list) => live && setFound(list),
        () => live && setFound([]),
      );
    }, 200);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [people, text, open]);

  // Events and files as you type (debounced), only where their tab shows them.
  useEffect(() => {
    const q = text.trim();
    if (!open || !q || q.includes(':') || (tab !== 'all' && tab !== 'events' && tab !== 'files')) {
      setEvents([]);
      setFiles([]);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      if (tab !== 'files') {
        const today = new Date();
        today.setHours(0, 0, 0, 0);
        calendar.search(q, today, new Date(today.getTime() + 365 * 86_400_000), SHOWN).then(
          (list) => live && setEvents(list),
          () => live && setEvents([]),
        );
      } else setEvents([]);
      if (tab !== 'events') {
        const v = `"${q.replace(/"/g, '').slice(0, MAX_QUERY - 2)}"`;
        api.request<{ value: FoundFile[] }>(`/me/attachments?$search=${encodeURIComponent(v)}`).then(
          (r) => live && setFiles((r.value ?? []).slice(0, SHOWN)),
          () => live && setFiles([]),
        );
      } else setFiles([]);
    }, 300);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [api, calendar, text, open, tab]);

  const limit = tab === 'all' ? SHOWN_ALL : SHOWN;
  const suggestions: Suggestion[] = [
    ...(tab === 'all' || tab === 'mail' ? matchingHistory(history, text).map((h): Suggestion => ({ kind: 'history', text: h })) : []),
    ...(tab === 'all' || tab === 'people' ? found.flatMap((p): Suggestion[] => (personAddress(p) ? [{ kind: 'person', person: p, address: personAddress(p) }] : [])) : []),
    ...(tab === 'all' || tab === 'events' ? events.slice(0, limit).map((event): Suggestion => ({ kind: 'event', event })) : []),
    ...(tab === 'all' || tab === 'files' ? files.slice(0, limit).map((file): Suggestion => ({ kind: 'file', file })) : []),
  ];
  const headingBefore = (i: number): string | null => {
    const k = suggestions[i].kind;
    if (k === 'history' || i === 0) return k === 'history' ? null : labelOf(k);
    return suggestions[i - 1].kind === k ? null : labelOf(k);
  };
  useEffect(() => setCursor(-1), [text, tab, open]);

  const run = (query: string, nextScope: SearchScope = scope) => {
    const q = query.trim().slice(0, MAX_QUERY);
    setOpen(false);
    if (!q) {
      exit();
      return;
    }
    const h = addToHistory(history, q);
    setHistory(h);
    saveHistory(h);
    setText(q);
    navigate({ pathname: folderPathOf(location.pathname), search: searchToUrl({ query: q, scope: nextScope }) });
    input.current?.blur();
  };

  const exit = () => {
    setText('');
    setOpen(false);
    navigate({ pathname: folderPathOf(location.pathname), search: '' });
  };

  const choose = (s: Suggestion) => {
    if (s.kind === 'event') {
      // Calendar shows the event search (the Shell keeps the query per app).
      setOpen(false);
      shellSearch.setQueryFor('calendar', text.trim());
      navigate('/calendar');
    } else if (s.kind === 'file') run(`"${s.file.name.replace(/"/g, '')}"`, 'all');
    else run(s.kind === 'history' ? s.text : `from:${s.address}`);
  };

  // The filter panel: opened with the filters of the shown search (or of what is typed).
  const filters = queryToFilters(active?.query ?? text);
  const openPanel = () => {
    setDraft(queryToFilters(text || active?.query || ''));
    setDraftScope(scope);
    setOpen(false);
    setPanel((p) => !p);
  };
  const applyPanel = () => {
    setPanel(false);
    setScope(draftScope);
    run(filtersToQuery(draft), draftScope);
  };
  const upd = (patch: Partial<SearchFilters>) => setDraft((d) => ({ ...d, ...patch }));
  useEffect(() => {
    if (!panel) return;
    const down = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setPanel(false);
    };
    document.addEventListener('mousedown', down);
    return () => document.removeEventListener('mousedown', down);
  }, [panel]);

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      setOpen(true);
      if (suggestions.length === 0) return;
      const d = e.key === 'ArrowDown' ? 1 : -1;
      const n = suggestions.length;
      setCursor((c) => (c + d >= n ? -1 : c + d < -1 ? n - 1 : c + d));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const s = cursor >= 0 ? suggestions[cursor] : undefined;
      if (s) choose(s);
      else run(text);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      if (open) setOpen(false);
      else if (active) exit();
      else {
        setText('');
        input.current?.blur();
      }
    }
  };

  const scopeLabel = SCOPE_LABEL[scope];
  const setScopeAndRun = (s: SearchScope) => {
    setScope(s);
    if (active) run(active.query, s);
  };
  const cursorId = cursor >= 0 && cursor < suggestions.length ? `searchSuggestion-${cursor}` : undefined;

  return (
    <div className={styles.root} ref={root}>
      <div className={mergeClasses(styles.box, focused && styles.boxFocused)} data-testid="mail-search-box">
        <Menu positioning="below-start" checkedValues={{ scope: [scope] }} onCheckedValueChange={(_, d) => setScopeAndRun(asScope(d.checkedItems[0]))}>
          <MenuTrigger disableButtonEnhancement>
            <Button id="searchScopeButtonId" appearance="transparent" size="small" className={styles.scope} icon={<ChevronDown12Regular />} iconPosition="after">
              {scopeLabel}
            </Button>
          </MenuTrigger>
          <MenuPopover>
            <MenuList>
              <MenuItemRadio name="scope" value="folder">
                Current folder
              </MenuItemRadio>
              <MenuItemRadio name="scope" value="subfolders">
                Subfolders
              </MenuItemRadio>
              <MenuItemRadio name="scope" value="all">
                All folders
              </MenuItemRadio>
            </MenuList>
          </MenuPopover>
        </Menu>
        {active ? (
          <Tooltip content="Exit search" relationship="label">
            <Button appearance="transparent" size="small" className={styles.small} icon={<ArrowLeft20Regular />} onClick={exit} />
          </Tooltip>
        ) : (
          <span className={styles.icon} aria-hidden>
            <Search20Regular />
          </span>
        )}
        <input
          ref={input}
          id="topSearchInput"
          className={styles.input}
          role="combobox"
          aria-label={LABEL}
          aria-expanded={open}
          aria-controls="searchSuggestions"
          aria-autocomplete="list"
          aria-activedescendant={cursorId}
          placeholder="Search"
          autoComplete="off"
          autoFocus={autoFocus}
          maxLength={MAX_QUERY}
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            setOpen(true);
          }}
          onFocus={() => {
            setFocused(true);
            setHistory(loadHistory());
            setOpen(true);
          }}
          onBlur={() => {
            setFocused(false);
            setOpen(false);
            onBlur?.();
          }}
          onKeyDown={onKeyDown}
        />
        {text && (
          <Tooltip content="Clear search" relationship="label">
            <Button
              appearance="transparent"
              size="small"
              className={styles.small}
              icon={<Dismiss16Regular />}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                setText('');
                input.current?.focus();
              }}
            />
          </Tooltip>
        )}
        <Tooltip content="Search filters" relationship="label">
          <Button
            id="filtersButtonId"
            appearance="transparent"
            size="small"
            className={styles.small}
            icon={<Filter20Regular />}
            aria-haspopup="true"
            aria-expanded={panel}
            aria-label={`Search filters, ${scopeLabel}, ${filterCount(filters)} other filters applied`}
            onClick={openPanel}
          />
        </Tooltip>
        <Tooltip content="Search" relationship="label">
          <Button appearance="transparent" size="small" className={styles.small} icon={<Search20Regular />} onMouseDown={(e) => e.preventDefault()} onClick={() => run(text)} />
        </Tooltip>
      </div>
      {panel && (
        <div className={styles.panel} role="dialog" aria-label="Search filters" onKeyDown={(e) => e.key === 'Escape' && setPanel(false)}>
          <div className={styles.panelTitle}>Search filters</div>
          <Field className={styles.panelField} orientation="horizontal" label="Search in">
            <Select appearance="underline" value={draftScope} onChange={(_, d) => setDraftScope(asScope(d.value))}>
              <option value="folder">Current folder</option>
              <option value="subfolders">Subfolders</option>
              <option value="all">All folders</option>
            </Select>
          </Field>
          <Field className={styles.panelField} orientation="horizontal" label="From">
            <Input appearance="underline" value={draft.from} maxLength={100} onChange={(_, d) => upd({ from: d.value })} />
          </Field>
          <Field className={styles.panelField} orientation="horizontal" label="To">
            <Input appearance="underline" value={draft.to} maxLength={100} onChange={(_, d) => upd({ to: d.value })} />
          </Field>
          <Field className={styles.panelField} orientation="horizontal" label="Cc">
            <Input appearance="underline" value={draft.cc} maxLength={100} onChange={(_, d) => upd({ cc: d.value })} />
          </Field>
          <Field className={styles.panelField} orientation="horizontal" label="Subject">
            <Input appearance="underline" value={draft.subject} maxLength={100} onChange={(_, d) => upd({ subject: d.value })} />
          </Field>
          <Field className={styles.panelField} orientation="horizontal" label="Keywords">
            <Input appearance="underline" value={draft.keywords} maxLength={MAX_QUERY} onChange={(_, d) => upd({ keywords: d.value })} />
          </Field>
          <div className={styles.panelRow}>
            <Field className={styles.panelField} orientation="horizontal" label="Start date">
              <Input appearance="underline" type="date" aria-label="Start date" value={draft.start} onChange={(_, d) => upd({ start: d.value })} />
            </Field>
            <Field className={styles.panelField} orientation="horizontal" label="End date">
              <Input appearance="underline" type="date" aria-label="End date" value={draft.end} onChange={(_, d) => upd({ end: d.value })} />
            </Field>
          </div>
          <Field className={styles.panelField} orientation="horizontal" label="Read status">
            <Select appearance="underline" value={draft.readStatus} onChange={(_, d) => upd({ readStatus: d.value as ReadStatus })}>
              <option value="any">Any</option>
              <option value="read">Read</option>
              <option value="unread">Unread</option>
            </Select>
          </Field>
          <Checkbox label="Attachments" checked={draft.hasAttachments} onChange={(_, d) => upd({ hasAttachments: !!d.checked })} />
          {(extra.flagged || draft.flagged) && <Checkbox label="Flagged" checked={draft.flagged} onChange={(_, d) => upd({ flagged: !!d.checked })} />}
          {(extra.mentions || draft.mentioned) && <Checkbox label="Mentions" checked={draft.mentioned} onChange={(_, d) => upd({ mentioned: !!d.checked })} />}
          {(extra.categories || draft.categories.length > 0) && (
            <Field className={styles.panelField} orientation="horizontal" label="Categories">
              <Select
                value=""
                onChange={(_, d) => d.value && !draft.categories.some((c) => c.toLowerCase() === d.value.toLowerCase()) && upd({ categories: [...draft.categories, d.value] })}
              >
                <option value="">Add a category</option>
                {master.list.map((m) => (
                  <option key={m.id} value={m.displayName}>
                    {m.displayName}
                  </option>
                ))}
              </Select>
              {draft.categories.length > 0 && (
                <div className={styles.panelRow}>
                  {draft.categories.map((c) => (
                    <Button key={c} size="small" appearance="outline" iconPosition="after" icon={<Dismiss16Regular />} aria-label={`Remove ${c}`} onClick={() => upd({ categories: draft.categories.filter((x) => x !== c) })}>
                      {c}
                    </Button>
                  ))}
                </div>
              )}
            </Field>
          )}
          <Menu>
            <MenuTrigger disableButtonEnhancement>
              <Button appearance="transparent" size="small" className={styles.addFilters}>
                Add filters
              </Button>
            </MenuTrigger>
            <MenuPopover>
              <MenuList>
                <MenuItem onClick={() => setExtra((x) => ({ ...x, flagged: true }))}>Flagged</MenuItem>
                <MenuItem onClick={() => setExtra((x) => ({ ...x, mentions: true }))}>Mentions</MenuItem>
                <MenuItem onClick={() => setExtra((x) => ({ ...x, categories: true }))}>Categories</MenuItem>
              </MenuList>
            </MenuPopover>
          </Menu>
          <div className={styles.panelButtons}>
            <Button onClick={() => setDraft(NO_FILTERS)}>Clear filters</Button>
            <Button appearance="primary" onClick={applyPanel}>
              Search
            </Button>
          </div>
        </div>
      )}
      {open && (
        // Clicks in the dropdown must not blur the box first.
        <div id="searchSuggestions" className={styles.dropdown} role="listbox" aria-label="Search Suggestions" onMouseDown={(e) => e.preventDefault()}>
          <TabList className={styles.tabs} size="small" selectedValue={tab} onTabSelect={(_, d) => setTab(d.value as Tab)}>
            <Tab value="all">All</Tab>
            <Tab value="mail">Mail</Tab>
            <Tab value="events">Events</Tab>
            <Tab value="people">People</Tab>
            <Tab value="files">Files</Tab>
          </TabList>
          {suggestions.length === 0 && <div className={styles.empty}>{text.trim() ? 'Press Enter to search.' : 'Your recent searches show here.'}</div>}
          {suggestions.map((s, i) => (
            <div key={s.kind === 'history' ? `h:${s.text}` : s.kind === 'person' ? `p:${s.address}` : s.kind === 'event' ? `e:${s.event.id}` : `f:${s.file.messageId}:${s.file.id}`}>
              {headingBefore(i) && <div className={styles.heading}>{headingBefore(i)}</div>}
              <div
                id={`searchSuggestion-${i}`}
                role="option"
                aria-selected={i === cursor}
                className={mergeClasses(styles.option, i === cursor && styles.optionActive)}
                onMouseEnter={() => setCursor(i)}
                onClick={() => choose(s)}
              >
                {s.kind === 'history' ? (
                  <>
                    <History20Regular />
                    <span>{s.text}</span>
                  </>
                ) : s.kind === 'event' ? (
                  <>
                    <Calendar20Regular />
                    <span>{s.event.subject || '(No title)'}</span>
                    <span className={styles.secondary}>{[whenOf(s.event), s.event.location?.displayName].filter(Boolean).join(' · ')}</span>
                  </>
                ) : s.kind === 'file' ? (
                  <>
                    <DocumentRegular fontSize={20} />
                    <span>{s.file.name}</span>
                    <span className={styles.secondary}>{[s.file.from, new Date(s.file.receivedDateTime).toLocaleDateString()].filter(Boolean).join(' · ')}</span>
                  </>
                ) : (
                  <>
                    <Avatar size={28} name={s.person.displayName || s.address} color="colorful" />
                    <span>{s.person.displayName || s.address}</span>
                    <span className={styles.secondary}>{s.address}</span>
                  </>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
