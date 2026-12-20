// Settings > Mail > Sync email (live capture settings-mail-sync-email); the Search folders page is SearchFolders.tsx.
// Sync email: Exchange's POP and IMAP settings of OWA (Options > Account > POP and IMAP settings): the server, port and
// encryption a mail app needs (`CASMailbox.InternalPopSettings` / `InternalImapSettings`).

import { Button, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Open20Regular } from '@fluentui/react-icons';
import { useEffect, useState } from 'react';
import type { MailService, SettingsApi } from '../api';
import { Hint, Page, SectionHeading, errorText } from '../parts';

const useStyles = makeStyles({
  row: { display: 'flex', columnGap: '16px', padding: '8px 0', borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  name: { width: '80px', fontWeight: tokens.fontWeightSemibold },
  list: { listStyleType: 'none', margin: '12px 0 0', padding: 0 },
  
});

export function SyncEmailPage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const [services, setServices] = useState<MailService[]>();
  const [shown, setShown] = useState(false);
  const [error, setError] = useState<string>();
  useEffect(() => {
    api.syncEmail().then(setServices, (e: unknown) => setError(errorText(e)));
  }, [api]);
  return (
    <Page title="Sync email" noFooter>
      <SectionHeading id="sync-popimap">POP and IMAP</SectionHeading>
      <Hint>Use these settings to connect an email app to this mailbox with POP, IMAP and SMTP.</Hint>
      <Button style={{ fontWeight: 400 }} icon={<Open20Regular />} iconPosition="after" aria-expanded={shown} onClick={() => setShown((s) => !s)}>
        View POP, IMAP, and SMTP settings
      </Button>
      <SectionHeading id="sync-settings">POP and IMAP settings</SectionHeading>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1 }}>{error}</Text>}
      {shown &&
        services?.map((s) => (
          <div key={s.name} className={styles.row}>
            <span className={styles.name}>{s.name}</span>
            <span>
              Server name: {s.server}
              <br />
              Port: {s.port}
              <br />
              Encryption method: {s.encryption}
            </span>
          </div>
        ))}
      {shown && services?.length === 0 && <Hint>No mail service is turned on for connections from other apps.</Hint>}
    </Page>
  );
}
