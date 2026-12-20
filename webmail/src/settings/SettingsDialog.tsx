// The Settings dialog (Outlook on the web's, analysis/raw/webmail-ref/settings): a modal with three columns, the
// categories (Account, General, Mail, Calendar, People) under a settings search box, the pages of the chosen category,
// and the page. Every page saves to where Exchange stores the setting (settings/api.ts).

import {
  Button,
  Dialog,
  DialogSurface,
  Input,
  Tab,
  TabList,
  Text,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import {
  Calendar20Regular,
  Dismiss24Regular,
  Mail20Regular,
  People20Regular,
  Person20Regular,
  Search16Regular,
  Settings20Regular,
} from '@fluentui/react-icons';
import { Fragment, useMemo, useState, type ReactElement } from 'react';
import { useApi } from '../api/context';
import type { User } from '../api/types';
import type { ThemeMode } from '../theme';
import { SettingsApi } from './api';
import { CategoriesPage, EmailAccountPage, SharedWithMePage, StoragePage } from './pages/Account';
import { AccessibilityPage, AppearancePage, LanguagePage } from './pages/General';
import { DistributionGroupsPage, NotificationsPage } from './pages/GeneralExtra';
import { AutomaticRepliesPage, ComposePage, JunkPage, MessageHandlingPage, RulesPage } from './pages/Mail';
import { FolderPanePage, ForwardingPage, MessageListPage, ReadingPanePage } from './pages/MailExtra';
import { CalendarViewPage, EventsInvitationsPage, SharedCalendarsPage, WorkHoursPage } from './pages/Calendar';
import { PeoplePage } from './pages/Other';
import { RetentionPoliciesPage } from './pages/Retention';
import { ConditionalFormattingPage } from './pages/ConditionalFormatting';
import { CustomizeActionsPage } from './pages/CustomizeActions';
import { QuickStepsPage } from './pages/QuickSteps';
import { SweepPage } from './pages/Sweep';
import { SignaturesPage } from './pages/Signatures';
import { PrivacyDataPage, SearchSettingsPage } from './pages/SearchPrivacy';
import { SyncEmailPage } from './pages/MailServices';
import { SearchFoldersPage } from './pages/SearchFolders';

const useStyles = makeStyles({
  surface: {
    // Outlook's dialog: 32px below the top of the window (its settings search box is at y 93).
    // Live 365: the dialog is 1280x866 at a 1702x946 window, 40px below the top.
    top: '40px',
    bottom: 'auto',
    width: 'calc(100vw - 96px)',
    maxWidth: '1280px',
    height: 'calc(100vh - 80px)',
    maxHeight: '866px',
    padding: 0,
    display: 'flex',
    overflow: 'hidden',
    position: 'relative',
  },
  l1: {
    width: '230px',
    flexShrink: 0,
    padding: '20px 0 0 10px',
    display: 'flex',
    flexDirection: 'column',
    gap: '8px',
    boxSizing: 'border-box',
  },
  title: { fontSize: tokens.fontSizeBase500, lineHeight: '20px', fontWeight: tokens.fontWeightSemibold, margin: '0 0 4px 10px', width: '174px' },
  search: { margin: '0 10px 8px 10px' },
  tab: { justifyContent: 'flex-start', padding: '6px 10px', borderRadius: tokens.borderRadiusMedium, minHeight: '32px', width: '202px', fontSize: tokens.fontSizeBase300, lineHeight: '20px' },
  tabNoIcon: { display: 'inline-block', width: '20px', flexShrink: 0 },
  l2: {
    width: '213px',
    flexShrink: 0,
    padding: '56px 8px 0',
    borderLeft: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    borderRight: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    boxSizing: 'border-box',
    overflowY: 'auto',
  },
  l2tab: { justifyContent: 'flex-start', width: '100%', borderRadius: tokens.borderRadiusMedium, fontSize: tokens.fontSizeBase300, lineHeight: '20px' },
  // Labels start at the left edge (a tab centres its label in the width of the bold one).
  tabContent: { justifyContent: 'flex-start' },
  panel: { flex: 1, minWidth: 0, padding: '20px 9px 16px 24px', display: 'flex', flexDirection: 'column', boxSizing: 'border-box' },
  close: { position: 'absolute', top: '12px', right: '12px', zIndex: 1, width: '32px', height: '32px', minWidth: '32px', padding: 0, fontWeight: tokens.fontWeightSemibold },
  noResults: { margin: '8px 20px', color: tokens.colorNeutralForeground3 },
});

interface PageDef {
  id: string;
  label: string;
}

interface Category {
  id: string;
  label: string;
  icon: ReactElement;
  pages: PageDef[];
}

// The pages of Outlook on the web's Settings, in its order and with its names (live captures settings-*, 2026-12-19;
// analysis/95-webmail.md §7.18, §7.33). Not built, and why: Copilot, Smart suggestions, Groups (Microsoft 365 cloud
// services), Templates (the cloud "My Templates" add-in), Quick Parts (Word building blocks: Exchange has none),
// Attachments (OneDrive / Google Drive storage accounts). Other areas add their pages here: Signatures (Account, after
// Automatic replies) and the Calendar pages.
const CATEGORIES: Category[] = [
  {
    id: 'account',
    label: 'Account',
    icon: <Person20Regular />,
    pages: [
      { id: 'accounts', label: 'Email account' },
      { id: 'sharedWithMe', label: 'Shared with me' },
      { id: 'automaticReplies', label: 'Automatic replies' },
      { id: 'signatures', label: 'Signatures' },
      { id: 'categories', label: 'Categories' },
      { id: 'storage', label: 'Storage' },
    ],
  },
  {
    id: 'general',
    label: 'General',
    icon: <Settings20Regular />,
    pages: [
      { id: 'language', label: 'Language and time' },
      { id: 'appearance', label: 'Appearance' },
      { id: 'notifications', label: 'Notifications' },
      { id: 'accessibility', label: 'Accessibility' },
      { id: 'distributionGroups', label: 'Distribution groups' },
      { id: 'privacyAndData', label: 'Privacy and data' },
      { id: 'search', label: 'Search' },
    ],
  },
  {
    id: 'mail',
    label: 'Mail',
    icon: <Mail20Regular />,
    pages: [
      { id: 'messageList', label: 'Message List' },
      { id: 'readingPane', label: 'Reading Pane' },
      { id: 'folderPane', label: 'Folder pane' },
      { id: 'compose', label: 'Compose' },
      { id: 'rules', label: 'Rules' },
      { id: 'conditionalFormatting', label: 'Conditional formatting' },
      { id: 'sweep', label: 'Sweep' },
      { id: 'junkEmail', label: 'Junk email' },
      { id: 'quickSteps', label: 'Quick steps' },
      { id: 'searchFolders', label: 'Search folders' },
      { id: 'customizeActions', label: 'Customize actions' },
      { id: 'syncEmail', label: 'Sync email' },
      { id: 'messageHandling', label: 'Message handling' },
      { id: 'forwarding', label: 'Forwarding' },
      { id: 'retentionPolicies', label: 'Retention policies' },
    ],
  },
  { id: 'calendar', label: 'Calendar', icon: <Calendar20Regular />, pages: [
      { id: 'view', label: 'View' },
      { id: 'events', label: 'Events and invitations' },
      { id: 'sharedCalendars', label: 'Shared calendars' },
      { id: 'workHours', label: 'Work hours and location' },
    ],
  },
  { id: 'people', label: 'People', icon: <People20Regular />, pages: [{ id: 'display', label: 'Display' }] },
];

/** `mail/rules` → [category, page]; unknown parts fall back to the first ones. */
export function resolvePage(path: string | undefined): [string, string] {
  const [c, p] = (path ?? '').split('/');
  const cat = CATEGORIES.find((x) => x.id === c) ?? CATEGORIES[1];
  const page = cat.pages.find((x) => x.id === p) ?? cat.pages[0];
  return [cat.id, page.id];
}

/** The pages whose name (or category's name) holds the search text. */
export function searchPages(text: string): { category: string; page: PageDef }[] {
  const q = text.trim().toLowerCase();
  if (!q) return [];
  return CATEGORIES.flatMap((c) => c.pages.filter((p) => p.label.toLowerCase().includes(q) || c.label.toLowerCase().includes(q)).map((page) => ({ category: c.id, page })));
}

export interface SettingsDialogProps {
  open: boolean;
  initialPage?: string;
  user: User;
  themeMode: ThemeMode;
  onThemeMode: (m: ThemeMode) => void;
  onCalendarSaved: () => void;
  onClose: () => void;
}

export function SettingsDialog(props: SettingsDialogProps) {
  // Mounted only while open: every opening reads the settings again.
  if (!props.open) return null;
  return <SettingsDialogBody {...props} />;
}

function SettingsDialogBody({ initialPage, user, themeMode, onThemeMode, onCalendarSaved, onClose }: SettingsDialogProps) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new SettingsApi(client), [client]);
  const [[category, page], setAt] = useState(() => resolvePage(initialPage));
  const [query, setQuery] = useState('');
  const cat = CATEGORIES.find((c) => c.id === category) ?? CATEGORIES[1];
  const found = searchPages(query);

  const content = (() => {
    switch (`${category}/${page}`) {
      case 'account/accounts':
        return <EmailAccountPage api={api} user={user} />;
      case 'account/sharedWithMe':
        return <SharedWithMePage api={api} />;
      case 'account/automaticReplies':
        return <AutomaticRepliesPage api={api} />;
      case 'account/signatures':
        return <SignaturesPage api={api} />;
      case 'account/categories':
        return <CategoriesPage />;
      case 'account/storage':
        return <StoragePage api={api} />;
      case 'general/language':
        return <LanguagePage api={api} />;
      case 'general/appearance':
        return <AppearancePage mode={themeMode} onMode={onThemeMode} />;
      case 'general/notifications':
        return <NotificationsPage api={api} />;
      case 'general/accessibility':
        return <AccessibilityPage api={api} />;
      case 'general/distributionGroups':
        return <DistributionGroupsPage api={api} />;
      case 'general/privacyAndData':
        return <PrivacyDataPage />;
      case 'general/search':
        return <SearchSettingsPage onGo={(path) => setAt(resolvePage(path))} />;
      case 'mail/searchFolders':
        return <SearchFoldersPage />;
      case 'mail/syncEmail':
        return <SyncEmailPage api={api} />;
      case 'mail/messageList':
        return <MessageListPage api={api} />;
      case 'mail/readingPane':
        return <ReadingPanePage api={api} />;
      case 'mail/folderPane':
        return <FolderPanePage />;
      case 'mail/compose':
        return <ComposePage api={api} />;
      case 'mail/rules':
        return <RulesPage api={api} />;
      case 'mail/conditionalFormatting':
        return <ConditionalFormattingPage />;
      case 'mail/sweep':
        return <SweepPage />;
      case 'mail/quickSteps':
        return <QuickStepsPage />;
      case 'mail/customizeActions':
        return <CustomizeActionsPage />;
      case 'mail/junkEmail':
        return <JunkPage api={api} />;
      case 'mail/messageHandling':
        return <MessageHandlingPage api={api} />;
      case 'mail/retentionPolicies':
        return <RetentionPoliciesPage api={api} />;
      case 'mail/forwarding':
        return <ForwardingPage api={api} />;
      case 'calendar/view':
        return <CalendarViewPage api={api} onSaved={onCalendarSaved} />;
      case 'calendar/events':
        return <EventsInvitationsPage api={api} onSaved={onCalendarSaved} />;
      case 'calendar/sharedCalendars':
        return <SharedCalendarsPage />;
      case 'calendar/workHours':
        return <WorkHoursPage api={api} onSaved={onCalendarSaved} />;
      case 'people/display':
        return <PeoplePage />;
      default:
        return null;
    }
  })();

  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface className={styles.surface} aria-label="Settings">
        <div className={styles.l1}>
          <h2 className={styles.title}>Settings</h2>
          <Input className={styles.search} contentBefore={<Search16Regular />} placeholder="Search settings" aria-label="Search settings" value={query} onChange={(_, d) => setQuery(d.value)} />
          {query.trim() ? (
            found.length ? (
              <TabList vertical aria-label="Search results" selectedValue={`${category}/${page}`} onTabSelect={(_, d) => setAt(String(d.value).split('/') as [string, string])}>
                {found.map(({ category: c, page: p }) => (
                  <Tab key={`${c}/${p.id}`} value={`${c}/${p.id}`} className={styles.tab} content={{ className: styles.tabContent }}>
                    {p.label}
                  </Tab>
                ))}
              </TabList>
            ) : (
              <Text className={styles.noResults}>No results</Text>
            )
          ) : (
            <TabList vertical aria-label="Settings categories" selectedValue={category} onTabSelect={(_, d) => setAt(resolvePage(String(d.value)))}>
              {CATEGORIES.map((c) => (
                // 365 draws the category icon on the chosen category only (settings-nav capture).
                <Tab key={c.id} value={c.id} icon={c.id === category ? c.icon : <span className={styles.tabNoIcon} aria-hidden />} className={styles.tab} content={{ className: styles.tabContent }}>
                  {c.label}
                </Tab>
              ))}
            </TabList>
          )}
        </div>
        <div className={styles.l2}>
          <TabList vertical aria-label={`${cat.label} settings`} selectedValue={page} onTabSelect={(_, d) => setAt([category, String(d.value)])}>
            {cat.pages.map((p) => (
              <Tab key={p.id} value={p.id} className={styles.l2tab} content={{ className: styles.tabContent }}>
                {p.label}
              </Tab>
            ))}
          </TabList>
        </div>
        <div className={styles.panel} role="tabpanel" aria-label={cat.pages.find((p) => p.id === page)?.label}>
          {/* A new page starts from what is stored. */}
          <Fragment key={`${category}/${page}`}>{content}</Fragment>
        </div>
        <Button className={styles.close} appearance="subtle" icon={<Dismiss24Regular style={{ flexShrink: 0 }} />} aria-label="Close settings" onClick={onClose} />
      </DialogSurface>
    </Dialog>
  );
}
