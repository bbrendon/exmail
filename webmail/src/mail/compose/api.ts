// The compose calls of /mail/api/v1 (crates/ex-webmail/src/compose.rs), shaped like Microsoft Graph's: drafts in
// Drafts (POST /me/messages, PATCH), answers the server builds with Outlook's quote block (createReply / createReplyAll
// / createForward), file attachments of a draft (base64), sending a draft.

import { ApiError, type ApiClient } from '../../api/client';
import type { ErrorBody, Message, Recipient, Sensitivity } from '../../api/types';

export type Importance = 'low' | 'normal' | 'high';
export type AnswerKind = 'reply' | 'replyAll' | 'forward';

/** The fields of a draft PATCH and POST take. */
export interface DraftFields {
  subject?: string;
  body?: { contentType: 'html' | 'text'; content: string };
  /** The sender chosen in the From field (the transport checks the right to send as it). */
  from?: Recipient;
  toRecipients?: Recipient[];
  ccRecipients?: Recipient[];
  bccRecipients?: Recipient[];
  importance?: Importance;
  sensitivity?: Sensitivity;
  isDeliveryReceiptRequested?: boolean;
  isReadReceiptRequested?: boolean;
  /** ISO time (UTC) the draft is to be sent at; null clears it. */
  deferredSendTime?: string | null;
}

/** One entry of the From field's list (`GET /sendAs`). */
export interface SendAsAddress {
  displayName: string;
  mail: string;
  kind: 'own' | 'sendAs' | 'sendOnBehalf';
}

/** An attachment as POST answers it. */
export interface DraftAttachment {
  id: string;
  name: string;
  contentType: string;
  size: number;
  isInline: boolean;
  contentId?: string | null;
}

/** Largest message the server takes by default (Exchange's MaxSendSize, 10 MB); a bigger file is refused before
 * upload with Outlook's message (the server's 413 says the same for a lower limit). */
export const MAX_MESSAGE_BYTES = 10 * 1024 * 1024;

/** A file's size once base64-encoded in the message (what counts against the limit). */
export function encodedSize(bytes: number): number {
  return Math.ceil(bytes / 3) * 4;
}

/** Outlook's text for an attachment over the limit. */
export function tooLargeText(name: string, limitBytes = MAX_MESSAGE_BYTES): string {
  return `The file '${name}' couldn't be attached because it exceeds the maximum size limit of ${Math.round(limitBytes / (1024 * 1024))} MB`;
}

const enc = encodeURIComponent;
const ANSWER_PATH: Record<AnswerKind, string> = { reply: 'createReply', replyAll: 'createReplyAll', forward: 'createForward' };

export class ComposeApi {
  constructor(private readonly api: ApiClient) {}

  create(fields: DraftFields): Promise<Message> {
    return this.api.request<Message>('/me/messages', { method: 'POST', body: fields });
  }

  update(id: string, fields: DraftFields): Promise<Message> {
    return this.api.request<Message>(`/me/messages/${enc(id)}`, { method: 'PATCH', body: fields });
  }

  /** The addresses the From field offers: the user's own and the mailboxes they may send as. */
  async sendAs(): Promise<SendAsAddress[]> {
    return (await this.api.request<{ value: SendAsAddress[] }>('/sendAs')).value;
  }

  get(id: string): Promise<Message> {
    return this.api.message(id);
  }

  answer(id: string, kind: AnswerKind): Promise<Message> {
    // The quoted "Sent:" line is written in the user's time zone (the browser's).
    return this.api.request<Message>(`/me/messages/${enc(id)}/${ANSWER_PATH[kind]}`, { method: 'POST', body: {}, headers: preferZone() });
  }

  send(id: string): Promise<void> {
    return this.api.request<void>(`/me/messages/${enc(id)}/send`, { method: 'POST' });
  }

  /** Discarding: Outlook moves the draft to Deleted Items (the server's DELETE). */
  discard(id: string): Promise<void> {
    return this.api.deleteMessage(id);
  }

  removeAttachment(id: string, attachmentId: string): Promise<void> {
    return this.api.request<void>(`/me/messages/${enc(id)}/attachments/${enc(attachmentId)}`, { method: 'DELETE' });
  }

  /**
   * Uploads a file attachment (base64 in JSON, like Graph's fileAttachment) with upload progress (0..1); fetch has no
   * upload progress, so this one call uses XMLHttpRequest.
   */
  addAttachment(
    id: string,
    a: { name: string; contentType: string; base64: string; isInline?: boolean; contentId?: string },
    onProgress?: (fraction: number) => void,
    signal?: AbortSignal,
  ): Promise<DraftAttachment> {
    const body = JSON.stringify({
      '@odata.type': '#microsoft.graph.fileAttachment',
      name: a.name,
      contentType: a.contentType || 'application/octet-stream',
      contentBytes: a.base64,
      ...(a.isInline ? { isInline: true, contentId: a.contentId } : {}),
    });
    return new Promise((ok, fail) => {
      const xhr = new XMLHttpRequest();
      xhr.open('POST', this.api.url(`/me/messages/${enc(id)}/attachments`));
      xhr.setRequestHeader('Content-Type', 'application/json');
      xhr.setRequestHeader('Accept', 'application/json');
      const csrf = this.api.csrfToken;
      if (csrf) xhr.setRequestHeader('X-CSRF-Token', csrf);
      xhr.upload.onprogress = (e) => e.lengthComputable && onProgress?.(e.loaded / e.total);
      xhr.onload = () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            ok(JSON.parse(xhr.responseText) as DraftAttachment);
          } catch {
            fail(new ApiError(xhr.status, 'BadResponse', 'The attachment could not be added.'));
          }
          return;
        }
        let code = `Http${xhr.status}`;
        let message = 'The attachment could not be added.';
        try {
          const b = JSON.parse(xhr.responseText) as ErrorBody;
          code = b.error?.code ?? code;
          message = b.error?.message ?? message;
        } catch {
          // Not JSON.
        }
        fail(new ApiError(xhr.status, code, message));
      };
      xhr.onerror = () => fail(new ApiError(0, 'NetworkError', 'The attachment could not be uploaded.'));
      xhr.onabort = () => fail(new ApiError(0, 'Aborted', 'The upload was cancelled.'));
      signal?.addEventListener('abort', () => xhr.abort());
      xhr.send(body);
    });
  }
}

/** A file's bytes as base64 (FileReader's data URL without its prefix). */
export function fileToBase64(file: Blob): Promise<string> {
  return new Promise((ok, fail) => {
    const r = new FileReader();
    r.onload = () => {
      const s = String(r.result ?? '');
      ok(s.slice(s.indexOf(',') + 1));
    };
    r.onerror = () => fail(r.error ?? new Error('The file could not be read.'));
    r.readAsDataURL(file);
  });
}

/** `Prefer: outlook.timezone="<the browser's IANA zone>"`, or nothing when the browser does not say. */
export function preferZone(): Record<string, string> {
  try {
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    return zone && /^[A-Za-z0-9_+\-/]{1,100}$/.test(zone) ? { Prefer: `outlook.timezone="${zone}"` } : {};
  } catch {
    return {};
  }
}
