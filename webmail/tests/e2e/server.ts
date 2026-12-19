// Starts a locally built exmail with the web mail client enabled, on a free port, with one test user.

import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdtempSync, openSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { connect, createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { request } from 'node:https';
import { fileURLToPath } from 'node:url';

export const USER = 'bob@example.com';
export const PASSWORD = 'Webmail-Test-1';
/** A second mailbox (meetings between two users). */
export const USER_B = 'erin@example.com';
export const PASSWORD_B = 'Webmail-Test-2';
export const PRODUCT_NAME = 'Contoso Mail';

export interface Server {
  url: string;
  dir: string;
  /** The inbound SMTP port (127.0.0.1). */
  smtpPort: number;
  stop(): Promise<void>;
}

function freePort(): Promise<number> {
  return new Promise((ok, fail) => {
    const s = createServer();
    s.once('error', fail);
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      s.close(() => ok(port));
    });
  });
}

function ping(url: string): Promise<number> {
  return new Promise((ok) => {
    const req = request(url, { rejectUnauthorized: false, timeout: 2000 }, (res) => {
      res.resume();
      ok(res.statusCode ?? 0);
    });
    req.on('error', () => ok(0));
    req.on('timeout', () => req.destroy());
    req.end();
  });
}

const binary = () => resolve(process.env.EXMAIL_BIN || fileURLToPath(new URL('../../../target/debug/exmail', import.meta.url)));

/** `extraToml` is appended to the config (after `[webmail]`, so only keys of that section or new sections). */
export async function startServer(extraToml = ''): Promise<Server> {
  const bin = binary();
  if (!existsSync(bin)) throw new Error(`${bin} not found: build exmail (after npm run build) or set EXMAIL_BIN`);
  const dir = mkdtempSync(join(tmpdir(), 'webmail-e2e-'));
  const port = await freePort();
  const smtpPort = await freePort();
  const cfg = join(dir, 'exmail.toml');
  writeFileSync(
    cfg,
    [
      'hostname = "mail.example.com"',
      'domains = ["example.com"]',
      `data_dir = ${JSON.stringify(join(dir, 'data'))}`,
      '[listen]',
      `https = "127.0.0.1:${port}"`,
      `smtp = "127.0.0.1:${smtpPort}"`,
      '[webmail]',
      'enabled = true',
      `product_name = ${JSON.stringify(PRODUCT_NAME)}`,
      extraToml,
      '',
    ].join('\n'),
  );
  const add = spawnSync(bin, ['-c', cfg, 'user', 'add', USER, '--name', 'Bob Example'], { input: PASSWORD + '\n', encoding: 'utf8' });
  if (add.status !== 0) throw new Error(`user add failed: ${add.stderr || add.stdout}`);
  const addB = spawnSync(bin, ['-c', cfg, 'user', 'add', USER_B, '--name', 'Erin Attendee'], { input: PASSWORD_B + '\n', encoding: 'utf8' });
  if (addB.status !== 0) throw new Error(`user add failed: ${addB.stderr || addB.stdout}`);
  const log = openSync(join(dir, 'exmail.log'), 'w');
  const proc: ChildProcess = spawn(bin, ['-c', cfg], { stdio: ['ignore', log, log], env: { ...process.env, RUST_LOG: 'info' } });
  const url = `https://127.0.0.1:${port}`;
  const deadline = Date.now() + 60_000;
  while ((await ping(`${url}/mail/api/v1/config`)) !== 200) {
    if (proc.exitCode !== null) throw new Error(`exmail exited (${proc.exitCode}); see ${join(dir, 'exmail.log')}`);
    if (Date.now() > deadline) throw new Error(`exmail did not answer on ${url}; see ${join(dir, 'exmail.log')}`);
    await new Promise((r) => setTimeout(r, 200));
  }
  return {
    url,
    dir,
    smtpPort,
    async stop() {
      if (proc.exitCode === null) {
        const exited = new Promise((r) => proc.once('exit', r));
        proc.kill('SIGTERM');
        await Promise.race([exited, new Promise((r) => setTimeout(r, 10_000))]);
        if (proc.exitCode === null) proc.kill('SIGKILL');
      }
      if (!process.env.KEEP_E2E_DIR) rmSync(dir, { recursive: true, force: true });
    },
  };
}

/** Runs an exmail cmdlet against the server's store, as an administrator would. */
export function cmdlet(server: Server, ...args: string[]): void {
  const r = spawnSync(binary(), ['-c', join(server.dir, 'exmail.toml'), ...args], { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`${args[0]} failed: ${r.stderr || r.stdout}`);
}

/**
 * Delivers a message to the running server over inbound SMTP (unauthenticated, as from another mail server), so it
 * goes through the server's own delivery and its live notifications. Resolves when the server accepted it (250).
 */
export function deliver(port: number, rcpt: string, from: string, data: string): Promise<void> {
  return new Promise((ok, fail) => {
    const sock = connect(port, '127.0.0.1');
    const steps = [`EHLO mx.example.net`, `MAIL FROM:<${from}>`, `RCPT TO:<${rcpt}>`, 'DATA', null, 'QUIT'];
    let buf = '';
    let step = -1;
    const timer = setTimeout(() => {
      sock.destroy();
      fail(new Error(`SMTP timed out at step ${step}: ${buf}`));
    }, 20_000);
    sock.setEncoding('utf8');
    sock.on('error', (e) => {
      clearTimeout(timer);
      fail(e);
    });
    sock.on('data', (chunk: string) => {
      buf += chunk;
      // A complete reply: its last line has a space after the code.
      const lines = buf.split('\r\n').filter(Boolean);
      const last = lines[lines.length - 1];
      if (!buf.endsWith('\r\n') || !last || last[3] !== ' ') return;
      const code = Number(last.slice(0, 3));
      buf = '';
      const expected = step === 3 ? 354 : step === 5 ? 221 : step === -1 ? 220 : 250;
      if (code !== expected) {
        clearTimeout(timer);
        sock.destroy();
        fail(new Error(`SMTP step ${step}: ${last}`));
        return;
      }
      step++;
      if (step >= steps.length) {
        clearTimeout(timer);
        sock.end();
        ok();
        return;
      }
      const cmd = steps[step];
      if (cmd === null) {
        const body = data.replace(/\r?\n/g, '\r\n').replace(/^\./gm, '..');
        sock.write(`${body}\r\n.\r\n`);
      } else sock.write(`${cmd}\r\n`);
    });
  });
}
