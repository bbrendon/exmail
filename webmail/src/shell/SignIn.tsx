import {
  Button,
  Card,
  Field,
  Input,
  MessageBar,
  MessageBarBody,
  Spinner,
  Text,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Mail48Regular } from '@fluentui/react-icons';
import { useEffect, useState, type FormEvent } from 'react';
import { ApiError } from '../api/client';
import { useApi } from '../api/context';
import type { PublicConfig, Session } from '../api/types';
import { currentMailbox } from '../mailbox';

const useStyles = makeStyles({
  page: {
    height: '100%',
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: tokens.colorNeutralBackground3,
  },
  card: { width: '440px', maxWidth: 'calc(100vw - 32px)', padding: '44px', boxSizing: 'border-box' },
  form: { display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalL },
  brand: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, color: tokens.colorBrandForeground1 },
  divider: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalM, color: tokens.colorNeutralForeground3 },
  rule: { flexGrow: 1, height: '1px', backgroundColor: tokens.colorNeutralStroke2 },
  actions: { display: 'flex', justifyContent: 'flex-end', marginTop: tokens.spacingVerticalS },
});

function message(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.code === 'InvalidCredentials') return 'Your account or password is incorrect.';
    if (e.status === 503) return 'The directory cannot be reached. Try again in a moment.';
    return e.message;
  }
  return 'The server cannot be reached.';
}

export function SignIn({ productName, onSignedIn }: { productName: string; onSignedIn: (s: Session) => void }) {
  const styles = useStyles();
  const api = useApi();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Undefined until the server has answered, null when it could not.
  const [config, setConfig] = useState<PublicConfig | null>();
  const oidc = config?.oidc;
  // Not before the answer: the form must not flash where passwords are turned off (the server refuses them anyway).
  const passwordLogin = config !== undefined && config?.passwordLogin !== false;

  // The identity provider button (`[webmail] oidc`); a failed sign-in at the provider comes back as ?error=1.
  useEffect(() => {
    let live = true;
    void api.publicConfig().then((c) => live && setConfig(c));
    return () => {
      live = false;
    };
  }, [api]);

  const submit = async (ev: FormEvent) => {
    ev.preventDefault();
    if (!passwordLogin) return;
    if (!username.trim() || !password) {
      setError('Enter your email address and password.');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await api.signIn(username.trim(), password));
    } catch (e) {
      setError(message(e));
      setPassword('');
    } finally {
      setBusy(false);
    }
  };

  return (
    <main className={styles.page}>
      <Card className={styles.card}>
        <form className={styles.form} onSubmit={submit} noValidate>
          <div className={styles.brand}>
            <Mail48Regular aria-hidden />
            <Text size={600} weight="semibold">
              {productName}
            </Text>
          </div>
          <Text as="h1" size={500} weight="semibold">
            Sign in
          </Text>
          {error && (
            <MessageBar intent="error">
              <MessageBarBody>{error}</MessageBarBody>
            </MessageBar>
          )}
          {config === undefined && <Spinner aria-label="Loading" />}
          {oidc && (
            <Button
              appearance={passwordLogin ? 'secondary' : 'primary'}
              size="large"
              as="a"
              href={`${oidc.loginUrl}?dest=${encodeURIComponent(`${currentMailbox.base}/`)}`}
            >
              Sign in with {oidc.name}
            </Button>
          )}
          {oidc && passwordLogin && (
            <div className={styles.divider} aria-hidden>
              <span className={styles.rule} />
              <Text size={200}>or</Text>
              <span className={styles.rule} />
            </div>
          )}
          {passwordLogin && (
            <>
              <Field label="Email address">
                <Input
                  name="username"
                  type="email"
                  autoComplete="username"
                  value={username}
                  onChange={(_, d) => setUsername(d.value)}
                  disabled={busy}
                  autoFocus
                />
              </Field>
              <Field label="Password">
                <Input
                  name="password"
                  type="password"
                  autoComplete="current-password"
                  value={password}
                  onChange={(_, d) => setPassword(d.value)}
                  disabled={busy}
                />
              </Field>
              <div className={styles.actions}>
                <Button appearance="primary" type="submit" disabled={busy} icon={busy ? <Spinner size="tiny" /> : undefined}>
                  Sign in
                </Button>
              </div>
            </>
          )}
        </form>
      </Card>
    </main>
  );
}
