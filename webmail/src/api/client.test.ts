import { describe, expect, it, vi } from 'vitest';
import { ApiClient, ApiError } from './client';
import { DEFAULT_SORT, viewQuery } from '../mail/listView';

interface Call {
  url: string;
  init: RequestInit;
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
}

/** A fetch that answers from a queue and records the calls. */
function fakeFetch(...answers: Response[]) {
  const calls: Call[] = [];
  const fn = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(input), init: init ?? {} });
    const next = answers.shift();
    if (!next) throw new Error('unexpected request ' + String(input));
    return next;
  });
  return { fetch: fn as unknown as typeof fetch, calls };
}

const header = (c: Call, name: string) => (c.init.headers as Record<string, string>)[name];
const user = { id: '1', displayName: 'Alice', mail: 'alice@example.com', userPrincipalName: 'alice@example.com' };

describe('ApiClient', () => {
  it('signs in with JSON and sends the CSRF token on later non-GET requests only', async () => {
    const f = fakeFetch(json(200, { csrfToken: 'tok-1', user }), json(200, user), new Response(null, { status: 204 }));
    const api = new ApiClient({ fetch: f.fetch });
    const s = await api.signIn('alice@example.com', 'pw');
    expect(s.user.mail).toBe('alice@example.com');
    expect(f.calls[0].url).toBe('/mail/api/v1/session');
    expect(f.calls[0].init.method).toBe('POST');
    expect(header(f.calls[0], 'Content-Type')).toBe('application/json');
    expect(JSON.parse(String(f.calls[0].init.body))).toEqual({ username: 'alice@example.com', password: 'pw' });
    expect(f.calls[0].init.credentials).toBe('same-origin');

    await api.me();
    expect(f.calls[1].url).toBe('/mail/api/v1/me');
    expect(header(f.calls[1], 'X-CSRF-Token')).toBeUndefined();

    await api.signOut();
    expect(f.calls[2].init.method).toBe('DELETE');
    expect(header(f.calls[2], 'X-CSRF-Token')).toBe('tok-1');
    expect(api.csrfToken).toBeNull();
  });

  it('reads the identity provider offer and the logout URL of its sessions', async () => {
    const f = fakeFetch(
      json(200, { productName: 'Mail', passwordLogin: true, oidc: { name: 'Authentik', loginUrl: '/mail/auth/login' } }),
      json(200, { csrfToken: 'tok-3', user }),
      json(200, { logoutUrl: 'https://idp.example/end-session/' }),
      new Response(null, { status: 204 }),
    );
    const api = new ApiClient({ fetch: f.fetch });
    expect((await api.publicConfig())?.oidc?.name).toBe('Authentik');
    await api.getSession();
    expect(await api.signOut()).toBe('https://idp.example/end-session/');
    expect(await api.signOut()).toBeNull();
  });

  it('reads the CSRF token from GET /session and answers null when signed out', async () => {
    const onUnauthenticated = vi.fn();
    const f = fakeFetch(json(200, { csrfToken: 'tok-2', user }), json(401, { error: { code: 'InvalidAuthenticationToken', message: 'Sign-in required.' } }));
    const api = new ApiClient({ fetch: f.fetch, onUnauthenticated });
    expect((await api.getSession())?.user.displayName).toBe('Alice');
    expect(api.csrfToken).toBe('tok-2');
    expect(await api.getSession()).toBeNull();
    expect(api.csrfToken).toBeNull();
  });

  it('turns a 401 into the sign-in page, but not a failed sign-in', async () => {
    const onUnauthenticated = vi.fn();
    const f = fakeFetch(
      json(401, { error: { code: 'InvalidCredentials', message: 'The user name or password is incorrect.' } }),
      json(401, { error: { code: 'InvalidAuthenticationToken', message: 'Sign-in required.' } }),
    );
    const api = new ApiClient({ fetch: f.fetch, onUnauthenticated });
    const err = await api.signIn('alice@example.com', 'wrong').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).code).toBe('InvalidCredentials');
    expect((err as ApiError).status).toBe(401);
    expect(onUnauthenticated).not.toHaveBeenCalled();

    await expect(api.mailFolders()).rejects.toMatchObject({ status: 401, code: 'InvalidAuthenticationToken' });
    expect(onUnauthenticated).toHaveBeenCalledTimes(1);
  });

  it('keeps the status when the error body is not JSON', async () => {
    const f = fakeFetch(new Response('oops', { status: 502, statusText: 'Bad Gateway' }));
    const api = new ApiClient({ fetch: f.fetch });
    await expect(api.me()).rejects.toMatchObject({ status: 502, code: 'Http502' });
  });

  it('follows next links of the API only', async () => {
    const folder = (id: string) => ({ id, displayName: id, parentFolderId: '1', childFolderCount: 0, unreadItemCount: 0, totalItemCount: 0, sizeInBytes: 0, isHidden: false, wellKnownName: null });
    const f = fakeFetch(
      json(200, { value: [folder('a'), folder('b')], '@odata.nextLink': '/mail/api/v1/me/mailFolders?$top=2&$skip=2' }),
      json(200, { value: [folder('c')], '@odata.nextLink': 'https://evil.example/steal' }),
    );
    const api = new ApiClient({ fetch: f.fetch });
    const all = await api.mailFolders();
    expect(all.map((x) => x.id)).toEqual(['a', 'b', 'c']);
    expect(f.calls.map((c) => c.url)).toEqual(['/mail/api/v1/me/mailFolders', '/mail/api/v1/me/mailFolders?$top=2&$skip=2']);
  });

  it('escapes folder ids in paths', async () => {
    const f = fakeFetch(json(200, { value: [] }));
    await new ApiClient({ fetch: f.fetch }).childFolders('a/b?c');
    expect(f.calls[0].url).toBe('/mail/api/v1/me/mailFolders/a%2Fb%3Fc/childFolders');
  });

  it('asks for one Focused Inbox view with a $filter and posts "Always move" overrides', async () => {
    const f = fakeFetch(json(200, { value: [] }), json(200, { value: [] }), json(201, {}));
    const api = new ApiClient({ fetch: f.fetch });
    await api.messages('inbox', 50, 0, viewQuery('other', 'all', DEFAULT_SORT));
    await api.messages('inbox', 50);
    await api.setClassificationOverride('news@x.example', 'other');
    expect(f.calls[0].url).toBe("/mail/api/v1/me/mailFolders/inbox/messages?$top=50&$skip=0&$filter=inferenceClassification%20eq%20'other'");
    expect(f.calls[1].url).toBe('/mail/api/v1/me/mailFolders/inbox/messages?$top=50&$skip=0');
    expect(f.calls[2].url).toBe('/mail/api/v1/me/inferenceClassification/overrides');
  });

  it('asks for another mailbox as /users/{address}, next links included, and leaves the session calls alone', async () => {
    const f = fakeFetch(
      json(200, { value: [{ id: '1' }], '@odata.nextLink': '/mail/api/v1/me/mailFolders?$skip=1' }),
      json(200, { value: [{ id: '2' }] }),
      json(200, { csrfToken: 'tok-4', user }),
    );
    const api = new ApiClient({ fetch: f.fetch, mailbox: 'engbox@example.com' });
    expect((await api.mailFolders()).map((x) => x.id)).toEqual(['1', '2']);
    await api.getSession();
    expect(f.calls.map((c) => c.url)).toEqual([
      '/mail/api/v1/users/engbox%40example.com/mailFolders',
      '/mail/api/v1/users/engbox%40example.com/mailFolders?$skip=1',
      '/mail/api/v1/session',
    ]);
    expect(api.eventsUrl).toBe('/mail/api/v1/users/engbox%40example.com/notifications');
    expect(api.attachmentUrl('5', '1')).toBe('/mail/api/v1/users/engbox%40example.com/messages/5/attachments/1/$value');
    expect(new ApiClient({ fetch: f.fetch }).eventsUrl).toBe('/mail/api/v1/events');
  });
});
