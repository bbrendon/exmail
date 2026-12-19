import { expect, test } from '@playwright/test';
import { createHash, createSign, generateKeyPairSync, randomBytes } from 'node:crypto';
import { createServer, type Server as HttpServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { PASSWORD, USER, startServer, type Server } from './server';

// Sign-in through the identity provider ([webmail] oidc) against a fake provider: discovery, JWKS, authorize (which
// signs in at once and sends the browser back), token and end-session endpoints; ES256 ID tokens.

const b64u = (b: Buffer | string) => Buffer.from(b).toString('base64url');
const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
const jwk = { ...publicKey.export({ format: 'jwk' }), use: 'sig', kid: 'k1' };

let idp: HttpServer;
let idpUrl = '';
let server: Server;
/** Where the provider sends the browser back to (the configured host name is not reachable here). */
let callbackUrl = '';
let loggedOut = 0;
const codes = new Map<string, { nonce: string; challenge: string }>();

/** The `[webmail]` keys (plus `extra` ones) and the `[oidc]` section for the fake provider. */
const oidcToml = (extra: string) =>
  `oidc = true\noidc_name = "Authentik"\n${extra}[oidc]\nissuer = "${idpUrl}"\nclient_id = "exmail-mail"\n`;

test.beforeAll(async () => {
  test.setTimeout(120_000);
  idp = createServer((req, res) => {
    const u = new URL(req.url ?? '/', idpUrl);
    const json = (v: unknown) => {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify(v));
    };
    if (u.pathname === '/.well-known/openid-configuration') {
      return json({
        issuer: idpUrl + '/',
        authorization_endpoint: idpUrl + '/authorize',
        token_endpoint: idpUrl + '/token',
        jwks_uri: idpUrl + '/jwks',
        end_session_endpoint: idpUrl + '/end-session/',
      });
    }
    if (u.pathname === '/jwks') return json({ keys: [jwk] });
    if (u.pathname === '/authorize') {
      const code = randomBytes(8).toString('hex');
      codes.set(code, { nonce: u.searchParams.get('nonce') ?? '', challenge: u.searchParams.get('code_challenge') ?? '' });
      res.statusCode = 302;
      res.setHeader('location', `${callbackUrl}/mail/auth/callback?code=${code}&state=${encodeURIComponent(u.searchParams.get('state') ?? '')}`);
      return res.end();
    }
    if (u.pathname === '/end-session/') {
      loggedOut++;
      res.setHeader('content-type', 'text/html');
      return res.end('<html><body>Signed out of the provider</body></html>');
    }
    if (u.pathname === '/token' && req.method === 'POST') {
      let body = '';
      req.on('data', (c) => (body += c));
      req.on('end', () => {
        const f = new URLSearchParams(body);
        const c = codes.get(f.get('code') ?? '');
        if (!c || b64u(createHash('sha256').update(f.get('code_verifier') ?? '').digest()) !== c.challenge) {
          res.statusCode = 400;
          return json({ error: 'invalid_grant' });
        }
        codes.delete(f.get('code') ?? '');
        const now = Math.floor(Date.now() / 1000);
        const head = b64u(JSON.stringify({ alg: 'ES256', typ: 'JWT', kid: 'k1' }));
        const claims = b64u(JSON.stringify({ iss: idpUrl + '/', aud: 'exmail-mail', sub: 'u1', email: USER, nonce: c.nonce, iat: now, exp: now + 3600 }));
        const sig = createSign('SHA256').update(`${head}.${claims}`).sign({ key: privateKey, dsaEncoding: 'ieee-p1363' });
        json({ access_token: 'at', token_type: 'Bearer', id_token: `${head}.${claims}.${b64u(sig)}` });
      });
      return;
    }
    res.statusCode = 404;
    res.end();
  });
  await new Promise<void>((ok) => idp.listen(0, '127.0.0.1', ok));
  idpUrl = `http://127.0.0.1:${(idp.address() as AddressInfo).port}`;
  server = await startServer(oidcToml(''));
  callbackUrl = server.url;
});

test.afterAll(async () => {
  await server?.stop();
  idp?.close();
});

test('the sign-in page offers the provider, sign-in lands in the mailbox, sign-out ends the provider session', async ({ page }) => {
  await page.goto(`${server.url}/mail/`);
  const button = page.getByRole('link', { name: 'Sign in with Authentik' });
  await expect(button).toBeVisible();
  // The password form stays.
  await expect(page.getByLabel('Email address')).toBeVisible();

  await button.click();
  const pane = page.getByRole('region', { name: 'Navigation pane' });
  await expect(pane.locator('[data-section="mailbox"]').getByRole('treeitem', { name: /^Inbox/ })).toBeVisible();
  await expect(page).toHaveURL(/\/mail\//);

  // Sign out through the account menu: the provider's logout page follows.
  await page.getByRole('button', { name: /Account manager/ }).click();
  await page.getByRole('menuitem', { name: 'Sign out of this account' }).click();
  await expect(page.getByText('Signed out of the provider')).toBeVisible();
  expect(loggedOut).toBe(1);
});

test('the password form still signs in', async ({ page }) => {
  await page.goto(`${server.url}/mail/`);
  await page.getByLabel('Email address').fill(USER);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
});

test('with oidc_only the page has no password form and the provider signs in', async ({ page }) => {
  const only = await startServer(oidcToml('oidc_only = true\n'));
  callbackUrl = only.url;
  try {
    await page.goto(`${only.url}/mail/`);
    const button = page.getByRole('link', { name: 'Sign in with Authentik' });
    await expect(button).toBeVisible();
    await expect(page.getByLabel('Email address')).toHaveCount(0);
    await expect(page.getByLabel('Password')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toHaveCount(0);
    await button.click();
    await expect(page.getByRole('region', { name: 'Navigation pane' })).toBeVisible();
  } finally {
    callbackUrl = server.url;
    await only.stop();
  }
});
