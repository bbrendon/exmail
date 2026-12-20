// Settings > Mail: Message list, Reading pane, Folder pane and Forwarding.

import { Checkbox, Field, Input, Radio, RadioGroup, Switch } from '@fluentui/react-components';
import { invalidateMailViewPrefs } from '../../mail/viewPrefs';
import type { ForwardingSettings, SettingsApi } from '../api';
import { saveLocalPrefs, useLocalPrefs, type Density, type TextSize } from '../local';
import { Hint, InfoTip, Page, SectionHeading, usePageState } from '../parts';

// ------------------------------------------------------------------------------------------- Message list

export function MessageListPage({ api }: { api: SettingsApi }) {
  const local = useLocalPrefs();
  type V = { focusedInbox: boolean; conversationSortOrder: 'newestOnTop' | 'newestOnBottom'; showConversationAsTree: boolean; showDeletedItems: boolean; density: Density; textSize: TextSize; conversationView: boolean };
  const state = usePageState<V>(
    async () => {
      const [layout, list] = await Promise.all([api.page('layout'), api.page('messageList')]);
      return { focusedInbox: layout.focusedInbox, conversationSortOrder: list.conversationSortOrder, showConversationAsTree: list.showConversationAsTree, showDeletedItems: local.showDeletedItems, density: local.density, textSize: local.textSize, conversationView: local.conversationView };
    },
    async (v) => {
      saveLocalPrefs({ density: v.density, textSize: v.textSize, conversationView: v.conversationView, showDeletedItems: v.showDeletedItems });
      const [layout, list] = await Promise.all([
        api.updatePage('layout', { focusedInbox: v.focusedInbox }),
        api.updatePage('messageList', { conversationSortOrder: v.conversationSortOrder, showConversationAsTree: v.showConversationAsTree, showDeletedItems: v.showDeletedItems }),
      ]);
      invalidateMailViewPrefs();
      return { focusedInbox: layout.focusedInbox, conversationSortOrder: list.conversationSortOrder, showConversationAsTree: list.showConversationAsTree, showDeletedItems: v.showDeletedItems, density: v.density, textSize: v.textSize, conversationView: v.conversationView };
    },
  );
  const v = state.value;
  // 365 (mail.runtime.m): "Message organization" `Ex0aoe` ("How do you want your messages to be organized?" `dtuf1b`): "Group into
  // conversations" `$KVv$c`, "Group messages by branches within conversations" `pOxXAc`, "Show email as individual messages" `E_Jffb`;
  // "Show deleted items" `ojTNte`; "Text size and spacing" `vMW6Dc` (Small / Medium / Large); "Layout" `BcWmn` with "Use multiple
  // rows for messages" `$HPmL` (the list's single-row density is `compact`).
  const organization = !v ? 'conversations' : !v.conversationView ? 'individual' : v.showConversationAsTree ? 'branches' : 'conversations';
  return (
    <Page title="Message List" state={state} auto>
      {v && (
        <>
          <SectionHeading id="focused">Focused Inbox</SectionHeading>
          <Hint>Do you want Outlook to sort your email to help you focus on what matters most?</Hint>
          <Checkbox label="Sort messages into Focused and Other" checked={v.focusedInbox} onChange={(_, d) => state.set({ focusedInbox: d.checked === true })} />
          <SectionHeading id="textsize">Text size and spacing</SectionHeading>
          <RadioGroup aria-labelledby="textsize" layout="horizontal" value={v.textSize} onChange={(_, d) => state.set({ textSize: d.value as TextSize })}>
            <Radio value="small" label="Small" />
            <Radio value="medium" label="Medium" />
            <Radio value="large" label="Large" />
          </RadioGroup>
          <SectionHeading id="conversations">Message organization</SectionHeading>
          <Hint>How do you want your messages to be organized?</Hint>
          <RadioGroup
            aria-labelledby="conversations"
            value={organization}
            onChange={(_, d) => state.set({ conversationView: d.value !== 'individual', showConversationAsTree: d.value === 'branches' })}
          >
            <Radio value="conversations" label="Group into conversations" />
            <Radio value="branches" label="Group messages by branches within conversations" />
            <Radio value="individual" label="Show email as individual messages" />
          </RadioGroup>
          <Checkbox label="Show deleted items" checked={v.showDeletedItems} onChange={(_, d) => state.set({ showDeletedItems: d.checked === true })} />
          <SectionHeading id="layout">Layout</SectionHeading>
          <InfoTip content="Show one line for each message, or several lines with the sender, subject and a preview." />
          <Checkbox label="Use multiple rows for messages" checked={v.density !== 'compact'} onChange={(_, d) => state.set({ density: d.checked === true ? 'roomy' : 'compact' })} />
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Reading pane

export function ReadingPanePage({ api }: { api: SettingsApi }) {
  const state = usePageState(
    async () => {
      const [layout, list] = await Promise.all([api.page('layout'), api.page('messageList')]);
      return { readingPanePosition: layout.readingPanePosition, conversationSortOrder: list.conversationSortOrder };
    },
    async (v) => {
      const [layout, list] = await Promise.all([
        api.updatePage('layout', { readingPanePosition: v.readingPanePosition }),
        api.updatePage('messageList', { conversationSortOrder: v.conversationSortOrder }),
      ]);
      invalidateMailViewPrefs();
      return { readingPanePosition: layout.readingPanePosition, conversationSortOrder: list.conversationSortOrder };
    },
  );
  const v = state.value;
  return (
    <Page title="Reading Pane" state={state} auto>
      {v && (
        <>
          {/* 365 (live capture settings-mail-reading-pane): Message organization, Layout, Joyful animations. The order of an open
              conversation is Exchange's ConversationSortOrder; Mark as read moved to Message handling, where 365 has it. */}
          <SectionHeading id="rp-org">Message organization</SectionHeading>
          <RadioGroup aria-labelledby="rp-org" value={v.conversationSortOrder} onChange={(_, d) => state.set({ conversationSortOrder: d.value as 'newestOnTop' | 'newestOnBottom' })}>
            <Radio value="newestOnTop" label="Show newest messages on top" />
            <Radio value="newestOnBottom" label="Show newest messages on bottom" />
          </RadioGroup>
          <SectionHeading id="pane">Layout</SectionHeading>
          <InfoTip content="Choose where to show the reading pane." />
          <RadioGroup aria-labelledby="pane" value={v.readingPanePosition} onChange={(_, d) => state.set({ readingPanePosition: d.value as 'right' | 'bottom' | 'off' })}>
            <Radio value="right" label="Show on the right" />
            <Radio value="bottom" label="Show on the bottom" />
            <Radio value="off" label="Hide reading pane" />
          </RadioGroup>
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Folder pane

export function FolderPanePage() {
  const local = useLocalPrefs();
  const state = usePageState<{ folderPaneOpen: boolean; folderSort: 'alpha' | 'custom' }>(
    async () => ({ folderPaneOpen: local.folderPaneOpen, folderSort: local.folderSort }),
    async (v) => {
      saveLocalPrefs({ folderPaneOpen: v.folderPaneOpen, folderSort: v.folderSort });
      return v;
    },
  );
  return (
    <Page title="Folder pane" state={state} auto>
      {state.value && (
        <>
          <SectionHeading>Layout</SectionHeading>
          <Checkbox label="Keep the folder pane open by default" checked={state.value.folderPaneOpen} onChange={(_, d) => state.set({ folderPaneOpen: d.checked === true })} />
          {/* 365 (`gVkCrd` "Sort folders"): "Order folders A to Z" `BBd9wb` and "Use custom order" `lsgAoe`. The folder pane reads it when it loads. */}
          <SectionHeading id="sort-folders">Sort folders</SectionHeading>
          <RadioGroup aria-labelledby="sort-folders" value={state.value.folderSort} onChange={(_, d) => state.set({ folderSort: d.value as 'alpha' | 'custom' })}>
            <Radio value="alpha" label="Order folders A to Z" />
            <Radio value="custom" label="Use custom order" />
          </RadioGroup>
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Forwarding

/** What the page may save: an address when forwarding is on (Exchange's `ForwardingSmtpAddress`). */
export function forwardingProblem(v: ForwardingSettings): string | undefined {
  if (!v.enabled) return undefined;
  const a = (v.address ?? '').trim();
  if (!a) return 'Enter the address to forward to.';
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(a) ? undefined : 'Enter a valid email address.';
}

export function ForwardingPage({ api }: { api: SettingsApi }) {
  const state = usePageState<ForwardingSettings>(
    () => api.page('forwarding'),
    (v) => {
      const p = forwardingProblem(v);
      if (p) return Promise.reject(new Error(p));
      return api.updatePage('forwarding', { enabled: v.enabled, address: v.enabled ? (v.address ?? '').trim() : null, keepCopy: v.keepCopy });
    },
  );
  const v = state.value;
  const problem = v ? forwardingProblem(v) : undefined;
  return (
    <Page title="Forwarding" state={state} auto>
      {v && (
        <>
          <Hint>Send a copy of every message that arrives in your mailbox to another email address.</Hint>
          <Switch label="Enable forwarding" checked={v.enabled} onChange={(_, d) => state.set({ enabled: d.checked })} />
          {v.enabled && (
            <>
              <Field label="Forward my email to:" validationMessage={problem && v.address ? problem : undefined} style={{ maxWidth: 420, marginTop: 8 }}>
                <Input type="email" value={v.address ?? ''} onChange={(_, d) => state.set({ address: d.value })} />
              </Field>
              <Checkbox label="Keep a copy of forwarded messages" checked={v.keepCopy} onChange={(_, d) => state.set({ keepCopy: d.checked === true })} />
            </>
          )}
        </>
      )}
    </Page>
  );
}
