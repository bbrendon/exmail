import { makeStyles, tokens } from '@fluentui/react-components';
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { useApi } from '../api/context';
import { LiveEvents } from '../api/events';
import { LiveContext } from '../api/live';
import { Navigate, Route, Routes, useLocation } from 'react-router-dom';
import { SearchContext, scopeOf, type SearchScope } from './search';
import type { User } from '../api/types';
import { MailView } from '../mail/MailView';
import type { ThemeMode, ThemeName } from '../theme';
import { SettingsProvider, useSettings } from '../settings/context';
import { SettingsDialog } from '../settings/SettingsDialog';
import { NewMailNotifier } from '../settings/notify';
import { AppBar } from './AppBar';
import { Header } from './Header';
import { CalendarView } from '../calendar/CalendarView';
import { PeopleView } from '../people/PeopleView';
import { TodoView } from '../todo/TodoView';

const useStyles = makeStyles({
  root: {
    height: '100%',
    display: 'grid',
    // analysis/95-webmail.md §2.1: a 48px title bar, a 48px app bar (+1px edge), all on the page background.
    gridTemplateRows: '48px minmax(0, 1fr)',
    gridTemplateColumns: '49px minmax(0, 1fr)',
    gridTemplateAreas: '"header header" "appbar main"',
    backgroundColor: tokens.colorNeutralBackground4,
    color: tokens.colorNeutralForeground2,
  },
  header: { gridArea: 'header' },
  appbar: { gridArea: 'appbar' },
  main: { gridArea: 'main', minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column' },
});

export interface ShellProps {
  productName: string;
  user: User;
  theme: ThemeName;
  themeMode: ThemeMode;
  onThemeMode: (m: ThemeMode) => void;
  onToggleTheme: () => void;
  onSignOut: () => void;
}

export function Shell({ productName, user, theme, themeMode, onThemeMode, onToggleTheme, onSignOut }: ShellProps) {
  const styles = useStyles();
  // The Settings dialog (title bar gear), at a page when one is asked for (`mail/rules`).
  const [settings, setSettings] = useState<{ page?: string } | null>(null);
  const openSettings = useCallback((page?: string) => setSettings({ page }), []);
  const api = useApi();
  // One event stream per signed-in page; a stream the server ended makes the app check the session (a 401 there
  // shows the sign-in page).
  const [live] = useState(() => new LiveEvents({ url: api.eventsUrl, onClosedByServer: () => void api.getSession().catch(() => undefined) }));
  useEffect(() => {
    live.start();
    const off = live.subscribe((e) => {
      if (e.type === 'signedOut') void api.getSession().catch(() => undefined);
    });
    return () => {
      off();
      live.stop();
    };
  }, [live, api]);
  // The title-bar search of the active app; another app starts with an empty one.
  const scope = scopeOf(useLocation().pathname);
  const [search, setSearch] = useState({ scope, query: '' });
  const query = search.scope === scope ? search.query : '';
  const searchValue = useMemo(() => ({ query, setQuery: (q: string) => setSearch({ scope, query: q }), setQueryFor: (s: SearchScope, q: string) => setSearch({ scope: s, query: q }) }), [query, scope]);
  return (
    <SearchContext.Provider value={searchValue}>
    <LiveContext.Provider value={live}>
    <SettingsProvider open={openSettings}>
    <div className={styles.root}>
      <Header className={styles.header} productName={productName} user={user} theme={theme} onToggleTheme={onToggleTheme} onOpenSettings={() => openSettings()} onSignOut={onSignOut} />
      <AppBar className={styles.appbar} />
      <div className={styles.main}>
        <Routes>
          <Route path="/" element={<Navigate to="/inbox" replace />} />
          <Route path="/calendar/*" element={<CalendarView user={user} />} />
          <Route path="/people/*" element={<PeopleView user={user} />} />
          <Route path="/todo/*" element={<TodoView user={user} />} />
          <Route path="/folder/:id/*" element={<MailView user={user} theme={theme} />} />
          <Route path="/:wellKnown/*" element={<MailView user={user} theme={theme} />} />
        </Routes>
      </div>
      <NewMailNotifier />
      <SettingsReloader>
        {(reloadCalendar) => (
          <SettingsDialog
            open={settings !== null}
            initialPage={settings?.page}
            user={user}
            themeMode={themeMode}
            onThemeMode={onThemeMode}
            onCalendarSaved={reloadCalendar}
            onClose={() => setSettings(null)}
          />
        )}
      </SettingsReloader>
    </div>
    </SettingsProvider>
    </LiveContext.Provider>
    </SearchContext.Provider>
  );
}

/** The calendar reload of the settings context, for the dialog rendered inside it. */
function SettingsReloader({ children }: { children: (reloadCalendar: () => void) => ReactNode }) {
  const reload = useSettings()?.reloadCalendar;
  return <>{children(reload ?? (() => undefined))}</>;
}
