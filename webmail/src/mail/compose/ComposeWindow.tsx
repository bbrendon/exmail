// The pop-out compose window (/mail/compose/{id}, opened by the form's Pop Out with window.open): the compose tabs of
// the ribbon above the form, nothing else (analysis/95-webmail.md §2.7, `compose-popout`). Sending or discarding
// closes the window; a window the script may not close goes to Drafts instead.

import { makeStyles, tokens } from '@fluentui/react-components';
import { useCallback, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import type { ThemeName } from '../../theme';
import { MailRibbon } from '../MailRibbon';
import { Compose, type ComposeController } from './Compose';

const useStyles = makeStyles({
  root: { height: '100%', display: 'flex', flexDirection: 'column', backgroundColor: tokens.colorNeutralBackground4, color: tokens.colorNeutralForeground2 },
  form: { flex: 1, minHeight: 0, display: 'flex', margin: '8px 8px 0 8px' },
});

export function ComposeWindow({ draftId, theme }: { draftId: string; theme: ThemeName }) {
  const styles = useStyles();
  const navigate = useNavigate();
  const [controller, setController] = useState<ComposeController | null>(null);
  const close = useCallback(() => {
    window.close();
    // Still here: not a window this page opened.
    setTimeout(() => navigate('/drafts', { replace: true }), 200);
  }, [navigate]);
  return (
    <div className={styles.root}>
      <MailRibbon
        composeOnly
        compose={controller}
        navOpen={false}
        onToggleNav={() => undefined}
        moveTargets={[]}
        onDelete={() => undefined}
        onMove={() => undefined}
        onToggleRead={() => undefined}
        onToggleFlag={() => undefined}
      />
      <div className={styles.form}>
        <Compose draftId={draftId} popout theme={theme} onClose={close} onController={setController} />
      </div>
    </div>
  );
}
