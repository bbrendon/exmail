// The three documents as hooks: loaded once per mount, a save by a settings page reaches the mail view at once.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useApi } from '../../api/context';
import type { MailFolder } from '../../api/types';
import { AutomationApi } from './api';
import type { CustomizeActionsDoc, FormatDoc, QuickStepsDoc } from './types';

const EVENT = 'wm:automation-saved';

function useDoc<T>(load: (a: AutomationApi) => Promise<T>, save: (a: AutomationApi, d: T) => Promise<T>, empty: T): { doc: T; loaded: boolean; save: (d: T) => Promise<T> } {
  const client = useApi();
  const api = useMemo(() => new AutomationApi(client), [client]);
  const [doc, setDoc] = useState<T>(empty);
  const [loaded, setLoaded] = useState(false);
  const loadRef = useMemo(() => ({ load }), []); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    let live = true;
    const run = () => loadRef.load(api).then((d) => live && (setDoc(d), setLoaded(true)), () => live && setLoaded(true));
    void run();
    window.addEventListener(EVENT, run);
    return () => {
      live = false;
      window.removeEventListener(EVENT, run);
    };
  }, [api, loadRef]);
  const saveDoc = useCallback(
    async (d: T) => {
      const saved = await save(api, d);
      setDoc(saved);
      window.dispatchEvent(new Event(EVENT));
      return saved;
    },
    [api], // eslint-disable-line react-hooks/exhaustive-deps
  );
  return { doc, loaded, save: saveDoc };
}

const NO_STEPS: QuickStepsDoc = { version: 1, quickSteps: [] };
const NO_RULES: FormatDoc = { rules: [] };
const NO_ACTIONS: CustomizeActionsDoc = { quickActions: ['delete', 'flag', 'pin', 'read'] };

export const useQuickStepsDoc = () => useDoc((a) => a.quickSteps(), (a, d) => a.saveQuickSteps(d), NO_STEPS);
export const useFormattingDoc = () => useDoc((a) => a.formatting(), (a, d) => a.saveFormatting(d), NO_RULES);
export const useCustomizeActionsDoc = () => useDoc((a) => a.customizeActions(), (a, d) => a.saveCustomizeActions(d), NO_ACTIONS);

/** The top-level folders (as the Rules page lists them), for the pickers of the settings pages and dialogs. */
export function useFolderList(): MailFolder[] {
  const client = useApi();
  const [folders, setFolders] = useState<MailFolder[]>([]);
  useEffect(() => {
    let live = true;
    client.mailFolders().then((r) => live && setFolders(r.filter((f) => !f.isHidden)), () => undefined);
    return () => {
      live = false;
    };
  }, [client]);
  return folders;
}

let seq = 0;
export function newId(): string {
  return `${Date.now().toString(36)}${(seq++).toString(36)}`;
}
