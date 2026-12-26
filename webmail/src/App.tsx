import { Button, FluentProvider, Link, Spinner, Text, makeStyles, tokens } from '@fluentui/react-components';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { useMatch } from 'react-router-dom';
import { ApiClient, ApiError, WEB_ACCESS_DISABLED } from './api/client';
import { ComposeWindow } from './mail/compose/ComposeWindow';
import type { Session, User } from './api/types';
import { ApiContext } from './api/context';
import { currentMailbox } from './mailbox';
import { productName } from './product';
import { Shell } from './shell/Shell';
import { SignIn } from './shell/SignIn';
import { initialMode, resolveTheme, saveMode, shellVars, themes, type ThemeMode } from './theme';

const useStyles = makeStyles({
  // On a div inside the provider: Fluent copies the provider's own classes to every portal (tooltips, menus),
  // which would then cover the page.
  // The page background behind every pane, the app bar and the title bar (§1.1).
  page: { height: '100%', backgroundColor: tokens.colorNeutralBackground4 },
  center: { height: '100%', display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalM, alignItems: 'center', justifyContent: 'center' },
});

/** `user` is the opened mailbox: the signed-in user's own, or another one (mailbox.ts). */
type State = { kind: 'loading' } | { kind: 'signedOut' } | { kind: 'signedIn'; user: User } | { kind: 'refused'; message: string };

export function App() {
  const styles = useStyles();
  const [mode, setMode] = useState<ThemeMode>(() => initialMode());
  const [prefersDark, setPrefersDark] = useState(() => globalThis.matchMedia?.('(prefers-color-scheme: dark)').matches ?? false);
  const theme = resolveTheme(mode, prefersDark);
  const [state, setState] = useState<State>({ kind: 'loading' });
  const api = useMemo(
    () =>
      new ApiClient({
        mailbox: currentMailbox.address,
        onUnauthenticated: () => setState({ kind: 'signedOut' }),
        onWebAccessDisabled: (message) => setState({ kind: 'refused', message }),
      }),
    [],
  );
  const name = useMemo(() => productName(), []);
  // The pop-out compose window: the form alone, without the shell (no app bar, no event stream).
  // (`/deeplink/compose/{id}` is the address Outlook on the web gives it; `/compose/{id}` stays.)
  const popoutOld = useMatch('/compose/:id');
  const popoutDeep = useMatch('/deeplink/compose/:id');
  const popout = popoutDeep ?? popoutOld;

  // Signed in: the own mailbox comes with the session, another one is asked for (and may be refused).
  const enter = useCallback(
    async (s: Session) => {
      if (currentMailbox.address === null) return setState({ kind: 'signedIn', user: s.user });
      try {
        setState({ kind: 'signedIn', user: await api.me() });
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) return; // the sign-in page is already up
        setState({ kind: 'refused', message: e instanceof ApiError ? e.message : 'The server cannot be reached.' });
      }
    },
    [api],
  );

  useEffect(() => {
    let live = true;
    api.getSession().then(
      (s) => live && (s ? void enter(s) : setState({ kind: 'signedOut' })),
      // A mailbox without web access is already told so.
      (e) => live && !(e instanceof ApiError && e.code === WEB_ACCESS_DISABLED) && setState({ kind: 'signedOut' }),
    );
    return () => {
      live = false;
    };
  }, [api, enter]);

  useEffect(() => {
    document.documentElement.style.colorScheme = theme;
  }, [theme]);

  // "System" follows the operating system's light/dark setting as it changes.
  useEffect(() => {
    const q = globalThis.matchMedia?.('(prefers-color-scheme: dark)');
    if (!q) return;
    const on = (e: MediaQueryListEvent) => setPrefersDark(e.matches);
    q.addEventListener('change', on);
    return () => q.removeEventListener('change', on);
  }, []);

  const changeMode = useCallback((m: ThemeMode) => {
    saveMode(m);
    setMode(m);
  }, []);
  const toggleTheme = useCallback(() => changeMode(theme === 'dark' ? 'light' : 'dark'), [changeMode, theme]);

  const signOut = useCallback(async () => {
    let logout: string | null = null;
    try {
      logout = await api.signOut();
    } finally {
      setState({ kind: 'signedOut' });
    }
    // A session from the identity provider also ends the provider's session.
    if (logout) globalThis.location.assign(logout);
  }, [api]);

  return (
    <FluentProvider theme={themes[theme]} id="app-provider">
      <ApiContext.Provider value={api}>
        <div className={styles.page} style={shellVars(theme)}>
          {state.kind === 'loading' && (
            <div className={styles.center}>
              <Spinner label="Loading..." />
            </div>
          )}
          {state.kind === 'signedOut' && (
            <SignIn productName={name} onSignedIn={(session) => void enter(session)} />
          )}
          {state.kind === 'refused' && (
            <main className={styles.center}>
              <Text as="h1" size={500} weight="semibold">
                {currentMailbox.address}
              </Text>
              <Text role="alert">{state.message}</Text>
              {currentMailbox.address === null ? (
                // The way to sign in as somebody else.
                <Button onClick={() => void signOut()}>Sign out</Button>
              ) : (
                <Link href="/mail/">Go to your own mailbox</Link>
              )}
            </main>
          )}
          {state.kind === 'signedIn' && popout?.params.id && <ComposeWindow draftId={popout.params.id} theme={theme} />}
          {state.kind === 'signedIn' && !popout?.params.id && (
            <Shell productName={name} user={state.user} theme={theme} themeMode={mode} onThemeMode={changeMode} onToggleTheme={toggleTheme} onSignOut={signOut} />
          )}
        </div>
      </ApiContext.Provider>
    </FluentProvider>
  );
}
