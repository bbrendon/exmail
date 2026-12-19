// People starts a message (Email, Share as vCard): the draft is made through the compose API and handed to the Mail
// view by its id, which opens it in the compose form (MailView reads `takePendingDraft` when it mounts).

import type { ApiClient } from '../api/client';
import { ComposeApi } from '../mail/compose/api';
import type { Recipient } from '../api/types';

const KEY = 'exmail.webmail.pendingDraft';

export function queuePendingDraft(id: string): void {
  try {
    sessionStorage.setItem(KEY, id);
  } catch {
    // Storage blocked: the draft stays in Drafts.
  }
}

/** The draft People queued, once. */
export function takePendingDraft(): string | null {
  try {
    const id = sessionStorage.getItem(KEY);
    if (id) sessionStorage.removeItem(KEY);
    return id && id.length <= 200 ? id : null;
  } catch {
    return null;
  }
}

/** A draft to `to`, with an optional vCard file; returns the draft id. */
export async function createDraftFor(client: ApiClient, to: Recipient[], vcard?: { name: string; text: string }, subject = ''): Promise<string> {
  const compose = new ComposeApi(client);
  const draft = await compose.create({ subject, toRecipients: to });
  if (vcard) {
    const bytes = new TextEncoder().encode(vcard.text);
    let bin = '';
    for (const b of bytes) bin += String.fromCharCode(b);
    await compose.addAttachment(draft.id, { name: vcard.name, contentType: 'text/vcard', base64: btoa(bin) });
  }
  return draft.id;
}
