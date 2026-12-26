// Typed client of exmail's web mail API (/mail/api/v1).
//
// - The session is an HttpOnly cookie (Path=/mail/); the CSRF token comes from the sign-in answer or
//   GET /session, is kept in memory only, and is sent as X-CSRF-Token on every request but GET/HEAD.
// - A 401 from any call but the sign-in itself means the session is gone: the token is dropped and
//   `onUnauthenticated` runs (the app then shows the sign-in page). A 401 from sign-in means bad credentials.

import type { Collection, ErrorBody, InferenceClass, MailFolder, Message, MessagePatch, MessageSummary, PublicConfig, Session, SharedMailbox, User } from './types';

export const API_BASE = '/mail/api/v1';

/** Most pages followed for one collection (a server bug must not loop the client forever). */
const MAX_PAGES = 50;

/** The error code of a mailbox whose web access an administrator turned off. */
export const WEB_ACCESS_DISABLED = 'ErrorWebAccessDisabled';

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
  }
}

export interface ApiClientOptions {
  /** Defaults to the global fetch. */
  fetch?: typeof fetch;
  /** Another mailbox the calls are about (`/me/...` becomes `/users/{address}/...`); the own one when absent. */
  mailbox?: string | null;
  /** Called when the session ended (any 401 but a failed sign-in). */
  onUnauthenticated?: () => void;
  /** Called when web access is turned off for the signed-in user or the mailbox asked for, with the server's words. */
  onWebAccessDisabled?: (message: string) => void;
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  /** The sign-in call: a 401 is a wrong password, not an ended session. */
  signIn?: boolean;
  /** Extra request headers (e.g. `Prefer: outlook.timezone="..."`). */
  headers?: Record<string, string>;
}

export class ApiClient {
  private csrf: string | null = null;
  private readonly fetchImpl: typeof fetch;
  private readonly onUnauthenticated?: () => void;
  private readonly onWebAccessDisabled?: (message: string) => void;
  private readonly mailbox: string | null;

  constructor(options: ApiClientOptions = {}) {
    this.fetchImpl = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
    this.onUnauthenticated = options.onUnauthenticated;
    this.onWebAccessDisabled = options.onWebAccessDisabled;
    this.mailbox = options.mailbox ?? null;
  }

  /** The URL of a path below the API base, or of an absolute one as next links give it, for the opened mailbox. */
  url(path: string): string {
    const rest = path.startsWith(API_BASE + '/') ? path.slice(API_BASE.length) : path;
    const own = this.mailbox !== null && /^\/me(?=[/?]|$)/.test(rest);
    return API_BASE + (own ? `/users/${encodeURIComponent(this.mailbox!)}${rest.slice(3)}` : rest);
  }

  /** The live event stream of the opened mailbox. */
  get eventsUrl(): string {
    return this.mailbox === null ? this.url('/events') : this.url('/me/notifications');
  }

  get csrfToken(): string | null {
    return this.csrf;
  }

  /** The current session, or null when not signed in. */
  async getSession(): Promise<Session | null> {
    try {
      const s = await this.request<Session>('/session');
      this.csrf = s.csrfToken;
      return s;
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) return null;
      throw e;
    }
  }

  async signIn(username: string, password: string): Promise<Session> {
    const s = await this.request<Session>('/session', { method: 'POST', body: { username, password }, signIn: true });
    this.csrf = s.csrfToken;
    return s;
  }

  /** The public settings of the sign-in page (the identity provider button), or null when they cannot be read. */
  async publicConfig(): Promise<PublicConfig | null> {
    try {
      return await this.request<PublicConfig>('/config');
    } catch {
      return null;
    }
  }

  /** Ends the session. Returns the identity provider's logout URL when the session came from it (go there next). */
  async signOut(): Promise<string | null> {
    try {
      const r = await this.request<{ logoutUrl?: string } | undefined>('/session', { method: 'DELETE' });
      return r?.logoutUrl ?? null;
    } finally {
      this.csrf = null;
    }
  }

  /** The other mailboxes the signed-in user has full access to. */
  sharedMailboxes(): Promise<SharedMailbox[]> {
    return this.collection<SharedMailbox>('/mailboxes');
  }

  /** The opened mailbox: the user's own, or the other one. */
  me(): Promise<User> {
    return this.request<User>('/me');
  }

  /** The folders below the top of the mailbox (all pages). */
  mailFolders(): Promise<MailFolder[]> {
    return this.collection<MailFolder>('/me/mailFolders');
  }

  /** A folder's child folders (all pages). */
  childFolders(id: string): Promise<MailFolder[]> {
    return this.collection<MailFolder>(`/me/mailFolders/${encodeURIComponent(id)}/childFolders`);
  }

  /** One folder (by id or well-known name). */
  mailFolder(id: string): Promise<MailFolder> {
    return this.request<MailFolder>(`/me/mailFolders/${encodeURIComponent(id)}`);
  }

  /** One page of a folder's messages, newest first unless `view` (listView.ts `viewQuery`) says otherwise. Continue with `nextPage(page['@odata.nextLink'])`. */
  messages(folder: string, top = 100, skip = 0, view = ''): Promise<Collection<MessageSummary>> {
    return this.request<Collection<MessageSummary>>(`/me/mailFolders/${encodeURIComponent(folder)}/messages?$top=${top}&$skip=${skip}${view}`);
  }

  /** "Always move to Focused / Other" for a sender (Graph's `inferenceClassification` override; also moves the sender's
   * messages already in the Inbox). */
  setClassificationOverride(address: string, cls: InferenceClass): Promise<unknown> {
    return this.request('/me/inferenceClassification/overrides', { method: 'POST', body: { classifyAs: cls, senderEmailAddress: { address } } });
  }

  /** The page a next link names (only links of this API are followed). */
  nextPage<T>(link: string | undefined): Promise<Collection<T>> | null {
    const next = nextPath(link);
    return next ? this.request<Collection<T>>(next) : null;
  }

  message(id: string): Promise<Message> {
    return this.request<Message>(`/me/messages/${encodeURIComponent(id)}`);
  }

  updateMessage(id: string, patch: MessagePatch): Promise<MessageSummary> {
    return this.request<MessageSummary>(`/me/messages/${encodeURIComponent(id)}`, { method: 'PATCH', body: patch });
  }

  moveMessage(id: string, destinationId: string): Promise<MessageSummary> {
    return this.request<MessageSummary>(`/me/messages/${encodeURIComponent(id)}/move`, { method: 'POST', body: { destinationId } });
  }

  /** Outlook's Delete: to Deleted Items, or for good from there. */
  deleteMessage(id: string): Promise<void> {
    return this.request<void>(`/me/messages/${encodeURIComponent(id)}`, { method: 'DELETE' });
  }

  /** The download URL of an attachment (a plain GET with the session cookie). */
  attachmentUrl(messageId: string, attachmentId: string): string {
    return this.url(`/me/messages/${encodeURIComponent(messageId)}/attachments/${encodeURIComponent(attachmentId)}/$value`);
  }

  /** Every item of a collection, following `@odata.nextLink`. */
  async collection<T>(path: string): Promise<T[]> {
    const items: T[] = [];
    let next: string | undefined = path;
    for (let page = 0; next !== undefined && page < MAX_PAGES; page++) {
      const body: Collection<T> = await this.request<Collection<T>>(next);
      items.push(...(body.value ?? []));
      next = nextPath(body['@odata.nextLink']);
    }
    return items;
  }

  /** `path`: below the API base (`/me`), or an absolute `/mail/api/v1/...` path as next links give it. */
  async request<T>(path: string, options: RequestOptions = {}): Promise<T> {
    const method = (options.method ?? 'GET').toUpperCase();
    const headers: Record<string, string> = { ...options.headers, Accept: 'application/json' };
    if (method !== 'GET' && method !== 'HEAD' && this.csrf) headers['X-CSRF-Token'] = this.csrf;
    let body: string | undefined;
    if (options.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      body = JSON.stringify(options.body);
    }
    const resp = await this.fetchImpl(this.url(path), { method, headers, body, credentials: 'same-origin' });
    if (resp.status === 401 && !options.signIn) {
      this.csrf = null;
      this.onUnauthenticated?.();
    }
    if (!resp.ok) {
      const error = await toError(resp);
      // A refused sign-in is shown by the sign-in page itself.
      if (error.code === WEB_ACCESS_DISABLED && !options.signIn) this.onWebAccessDisabled?.(error.message);
      throw error;
    }
    if (resp.status === 204 || method === 'HEAD') return undefined as T;
    const text = await resp.text();
    return (text ? JSON.parse(text) : undefined) as T;
  }
}

/** A next link of our own API, or undefined (a link to anywhere else is not followed). */
function nextPath(link: string | undefined): string | undefined {
  if (!link) return undefined;
  if (link.startsWith(API_BASE + '/')) return link;
  try {
    const u = new URL(link);
    if (typeof location !== 'undefined' && u.origin !== location.origin) return undefined;
    return u.pathname.startsWith(API_BASE + '/') ? u.pathname + u.search : undefined;
  } catch {
    return undefined;
  }
}

async function toError(resp: Response): Promise<ApiError> {
  let code = `Http${resp.status}`;
  let message = resp.statusText || `Request failed (${resp.status})`;
  try {
    const body = (await resp.json()) as ErrorBody;
    if (body.error?.code) code = body.error.code;
    if (body.error?.message) message = body.error.message;
  } catch {
    // Not JSON: keep the status.
  }
  return new ApiError(resp.status, code, message);
}
