// Settings > Account > Signatures (365's page of that name): the email signature and which messages get it. Exchange
// keeps one signature per mailbox, in the same OWA.UserOptions entries /owa/ writes (`SignatureHtml`,
// `AutoAddSignature`, `AutoAddSignatureOnReply`; crates/ex-webmail/src/settings.rs), so both clients share it.
// 365: locale-consolidated "You can add and modify signatures ...", "For new messages", "For replies and forwards".

import { Checkbox } from '@fluentui/react-components';
import { invalidateComposePrefs } from '../compose';
import type { SettingsApi } from '../api';
import { Hint, Page, RichText, SectionHeading, usePageState } from '../parts';

export function SignaturesPage({ api }: { api: SettingsApi }) {
  const state = usePageState(
    () => api.page('signature'),
    async (v, o) => {
      const s = await api.updatePage('signature', { html: v.html, autoAddOnNew: v.autoAddOnNew, autoAddOnReply: v.autoAddOnReply });
      if (v.html !== o.html || v.autoAddOnNew !== o.autoAddOnNew || v.autoAddOnReply !== o.autoAddOnReply) invalidateComposePrefs();
      return s;
    },
  );
  const v = state.value;
  return (
    <Page title="Signatures" state={state}>
      {v && (
        <>
          <Hint>You can add and modify signatures that can be added to your emails. You can also choose which signature to add by default to your new emails and replies.</Hint>
          <SectionHeading>Email signature</SectionHeading>
          <RichText label="Email signature" value={v.html} resetKey={state.version} onChange={(html) => state.set({ html })} />
          <SectionHeading>Select default signatures</SectionHeading>
          <div>
            <Checkbox label="For new messages" checked={v.autoAddOnNew} onChange={(_, d) => state.set({ autoAddOnNew: d.checked === true })} />
          </div>
          <div>
            <Checkbox label="For replies and forwards" checked={v.autoAddOnReply} onChange={(_, d) => state.set({ autoAddOnReply: d.checked === true })} />
          </div>
        </>
      )}
    </Page>
  );
}
