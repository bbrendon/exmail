// Sweep, Quick steps, the Flag submenu and Create rule for the mail view (analysis/95-webmail.md §7.20): the commands
// (`MessageAutomation`, carried on `MessageExtras.automation` to the ribbon, row menu and reading pane) and their dialogs.

import { Button, Text, makeStyles, tokens } from '@fluentui/react-components';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactElement } from 'react';
import { useApi } from '../../api/context';
import type { MailFolder, MessagePatch, MessageSummary } from '../../api/types';
import { prefillRule } from '../../settings/rulePrefill';
import { useSettings } from '../../settings/context';
import { localPrefs, noticeDuration } from '../../settings/local';
import type { MessageExtras } from '../messageExtras';
import { senderAddress } from '../messageExtras';
import { AutomationApi } from './api';
import { CreateRuleDialog, FlagDateDialog, ReminderDialog, SweepDialog, type SweepChoice } from './AutomationDialogs';
import { useQuickStepsDoc } from './docs';
import { flagDates, flagPatch, utc, type FlagDates, type FlagWhen } from './flagDates';
import { requestNewQuickStep } from './intent';
import type { MessageAutomation } from './MessageAutomation';
import { runQuickStep, stepForHotkey } from './quickSteps';

const useStyles = makeStyles({
  status: {
    position: 'fixed',
    left: '50%',
    bottom: '24px',
    transform: 'translateX(-50%)',
    zIndex: 1000,
    padding: '8px 16px',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: tokens.colorNeutralBackground1,
    boxShadow: tokens.shadow16,
    border: `1px solid ${tokens.colorNeutralStroke2}`,
  },
});

export interface AutomationOptions {
  extras: MessageExtras;
  /** The folder shown. */
  folder?: MailFolder;
  folders: MailFolder[];
  updateMany: (ids: string[], patch: MessagePatch) => void;
  removeMany: (ids: string[]) => void;
  moveMany: (ids: string[], folderId: string) => void;
  categorizeMany: (ids: string[], name: string, on: boolean) => void;
  answer: (id: string, kind: 'reply' | 'replyAll' | 'forward') => void;
  refresh: () => void;
  /** The messages the shortcuts of the quick steps act on. */
  selected: MessageSummary[];
}

export function useAutomation(o: AutomationOptions): { extras: MessageExtras; ui: ReactElement } {
  const client = useApi();
  const api = useMemo(() => new AutomationApi(client), [client]);
  const settings = useSettings();
  const styles = useStyles();
  const { doc } = useQuickStepsDoc();
  const [sweeping, setSweeping] = useState<MessageSummary>();
  const [dating, setDating] = useState<MessageSummary[]>();
  const [reminding, setReminding] = useState<MessageSummary[]>();
  const [ruling, setRuling] = useState<MessageSummary>();
  const [notice, setNotice] = useState<string>();
  const timer = useRef<number>();
  const tell = useCallback((text: string) => {
    // Settings > Mail > Message handling > Action confirmations, General > Accessibility > Adjust timing.
    const ms = noticeDuration(text);
    if (ms === null) return;
    setNotice(text);
    window.clearTimeout(timer.current);
    if (ms > 0) timer.current = window.setTimeout(() => setNotice(undefined), ms);
  }, []);
  const opt = useRef(o);
  opt.current = o;

  // The standing sweep rules run when the mail view opens (exmail has no mailbox assistant that runs them on a timer).
  useEffect(() => {
    void api.runSweepRules().then((r) => r.moved > 0 && opt.current.refresh(), () => undefined);
  }, [api]);

  const automation = useMemo<MessageAutomation>(
    () => ({
      quickSteps: doc.quickSteps,
      runQuickStep: (step, ms) => {
        const c = opt.current;
        runQuickStep(step, ms, {
          update: (ids, patch) => c.updateMany(ids, patch as MessagePatch),
          move: c.moveMany,
          copy: (ids, f) => c.extras.onCopy(ids, f),
          remove: c.removeMany,
          categorize: (ids, name) => c.categorizeMany(ids, name, true),
          answer: (m, kind) => c.answer(m.id, kind),
        });
        tell(`${step.name} done`);
      },
      manageQuickSteps: () => settings?.open('mail/quickSteps'),
      newQuickStep: () => {
        requestNewQuickStep();
        settings?.open('mail/quickSteps');
      },
      sweep: (m) => setSweeping(m),
      flagWhen: (ms, when) => opt.current.updateMany(ms.map((m) => m.id), { flag: flagPatch(flagDates(when, new Date())) }),
      flagCustom: (ms) => setDating(ms),
      addReminder: (ms) => setReminding(ms),
      createRuleDialog: (m) => setRuling(m),
      setQuickActions: () => settings?.open('mail/customizeActions'),
      createRuleFrom: (m) => {
        const a = senderAddress(m);
        prefillRule({
          name: a ? `Messages from ${a}` : 'New rule',
          conditions: {
            ...(a ? { fromAddresses: [{ emailAddress: { name: m.from?.emailAddress.name || a, address: a } }] } : {}),
          },
        });
        settings?.open('mail/rules');
      },
    }),
    [doc.quickSteps, settings, tell],
  );

  // Ctrl+Shift+1..9: the quick step with that shortcut (365 shortcut table: "Quick step shortcut").
  const stepsRef = useRef(doc.quickSteps);
  stepsRef.current = doc.quickSteps;
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !(e.ctrlKey || e.metaKey) || !e.shiftKey || e.altKey) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
      const digit = /^Digit([1-9])$/.exec(e.code)?.[1] ?? (/^[1-9]$/.test(e.key) ? e.key : undefined);
      const step = digit ? stepForHotkey(stepsRef.current, Number(digit)) : undefined;
      const ms = opt.current.selected;
      if (!step || ms.length === 0) return;
      e.preventDefault();
      automation.runQuickStep(step, ms);
    };
    document.addEventListener('keydown', on);
    return () => document.removeEventListener('keydown', on);
  }, [automation]);

  const doSweep = (c: SweepChoice) => {
    const m = sweeping;
    const sender = m?.from?.emailAddress.address;
    if (!m || !sender) return;
    setSweeping(undefined);
    void api.sweep({ ...c, sender, folderId: m.parentFolderId }).then(
      (r) => {
        tell(r.moved === 1 ? '1 message swept' : `${r.moved} messages swept`);
        opt.current.refresh();
      },
      () => tell("Couldn't sweep the messages"),
    );
  };
  const doDate = (d: FlagDates) => {
    const ms = dating ?? [];
    setDating(undefined);
    opt.current.updateMany(ms.map((m) => m.id), { flag: flagPatch(d) });
  };
  const doReminder = (at: Date) => {
    const ms = reminding ?? [];
    setReminding(undefined);
    // The reminder rides on the message's flag (Outlook "Add reminder"): flagged, with PidLidReminderSet/Time.
    opt.current.updateMany(ms.map((m) => m.id), { flag: { flagStatus: 'flagged' }, reminderDateTime: utc(at) });
    tell('Reminder added');
  };
  const extras = useMemo<MessageExtras>(() => ({ ...o.extras, automation }), [o.extras, automation]);

  const ui = (
    <>
      {notice && (
        <div className={styles.status} role="status" data-testid="automation-notice">
          <Text>{notice}</Text>
          {localPrefs().noticesStay && <Button size="small" appearance="transparent" aria-label="Dismiss" onClick={() => setNotice(undefined)}>Dismiss</Button>}
        </div>
      )}
      <SweepDialog message={sweeping} folder={o.folders.find((f) => f.id === sweeping?.parentFolderId) ?? o.folder} folders={o.folders} onClose={() => setSweeping(undefined)} onSweep={doSweep} />
      <ReminderDialog key={reminding ? 'open' : 'closed'} open={!!reminding} count={reminding?.length ?? 0} onClose={() => setReminding(undefined)} onSet={doReminder} />
      <CreateRuleDialog
        key={ruling?.id ?? 'closed'}
        message={ruling}
        folders={o.folders}
        onClose={() => setRuling(undefined)}
        onCreate={(f) => {
          const m = ruling;
          setRuling(undefined);
          if (m) opt.current.extras.onRuleMove(m, f.id, f.displayName);
        }}
        onMore={() => {
          const m = ruling;
          setRuling(undefined);
          if (m) automation.createRuleFrom(m);
        }}
      />
      <FlagDateDialog key={dating ? 'open' : 'closed'} open={!!dating} count={dating?.length ?? 0} onClose={() => setDating(undefined)} onSet={doDate} />
    </>
  );
  return { extras, ui };
}

export type { FlagWhen };
