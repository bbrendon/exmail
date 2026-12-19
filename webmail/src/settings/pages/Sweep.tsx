// Settings > Mail > Sweep: the standing sweep rules ("Sweep rules" `bPqeNb`, "Search sweep rules by sender" `e_M3Sb`,
// "Your sweep rules for:" `qV3W_`; "keep the latest message and move the rest to {0}." `CE5VHd`, "move all email older
// than {0} days to {1}." `YcDY9c`). Rules are made by Sweep > "Always ...", kept by crates/ex-webmail/src/sweep.rs.

import { Button, Input, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Delete20Regular } from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import { useApi } from '../../api/context';
import { AutomationApi } from '../../mail/automation/api';
import type { SweepRule } from '../../mail/automation/types';
import { Hint, Page, errorText } from '../parts';

const useStyles = makeStyles({
  list: { listStyleType: 'none', margin: '12px 0 0', padding: 0 },
  item: { display: 'flex', alignItems: 'center', columnGap: '8px', padding: '8px 0', borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  grow: { flex: 1, minWidth: 0 },
  muted: { color: tokens.colorNeutralForeground3 },
});

/** What the rule does, in 365's words. */
export function describeSweep(r: SweepRule): string {
  const verb = r.action === 'delete' ? 'delete' : r.action === 'archive' ? 'archive' : 'move';
  const to = r.action === 'move' ? ` to ${r.destinationName || 'the folder'}` : r.action === 'archive' ? ' to Archive' : '';
  const from = r.folderName || 'Inbox';
  if (r.mode === 'keepLatest') return `In ${from}: keep the latest ${r.keep === 1 ? 'message' : `${r.keep} messages`} and ${verb} the rest${to}.`;
  if (r.mode === 'olderThan') return `In ${from}: ${verb} all email older than ${r.days === 1 ? 'one day' : `${r.days} days`}${to}.`;
  return `In ${from}: ${verb} all messages${to}.`;
}

export function SweepPage() {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new AutomationApi(client), [client]);
  const [rules, setRules] = useState<SweepRule[]>();
  const [q, setQ] = useState('');
  const [error, setError] = useState<string>();
  useEffect(() => {
    api.sweepRules().then(setRules, (e: unknown) => setError(errorText(e)));
  }, [api]);
  const shown = (rules ?? []).filter((r) => r.sender.toLowerCase().includes(q.trim().toLowerCase()));
  return (
    <Page title="Sweep" noFooter>
      <Hint>Use Sweep to quickly delete, archive, or move unwanted email in your Inbox from a particular sender. Open it from the ribbon to create rules.</Hint>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1, display: 'block', marginTop: 8 }}>{error}</Text>}
      {/* 365: the search box is always there ("Search sweep rules by sender", `e_M3Sb`). */}
      <Input style={{ marginTop: 12, width: '100%', maxWidth: 360 }} aria-label="Search sweep rules by sender" placeholder="Search sweep rules by sender" value={q} onChange={(_, d) => setQ(d.value)} />
      {rules && rules.length === 0 && (
        <div style={{ marginTop: 12 }}>
          <Hint>You don't have any sweep rules yet.</Hint>
        </div>
      )}
      {rules && rules.length > 0 && (
        <>
          <ul className={styles.list} aria-label="Sweep rules">
            {shown.map((r) => (
              <li key={r.id} className={styles.item}>
                <span className={styles.grow}>
                  <Text weight="semibold" block>
                    {r.sender}
                  </Text>
                  <Text size={200} className={styles.muted} block>
                    {describeSweep(r)}
                  </Text>
                </span>
                <Button
                  appearance="subtle"
                  icon={<Delete20Regular />}
                  aria-label={`Delete the sweep rule for ${r.sender}`}
                  onClick={() => void api.deleteSweepRule(r.id).then(() => setRules((l) => l?.filter((x) => x.id !== r.id)), (e: unknown) => setError(errorText(e)))}
                />
              </li>
            ))}
          </ul>
        </>
      )}
    </Page>
  );
}
