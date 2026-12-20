// What Settings gives the compose form: the signature of Account > Signatures (inserted into a new message and into
// replies and forwards when the user chose so) and the default font of Mail > Compose and reply. Loaded once per page and
// reloaded after either page is saved.

import { useEffect, useState } from 'react';
import { useApi } from '../api/context';
import type { ApiClient } from '../api/client';
import { SettingsApi, type ComposeSettings, type SignatureSettings } from './api';

export interface ComposePrefs {
  signature: SignatureSettings;
  font: ComposeSettings;
}

/** HTML font sizes 1..7 in points (OWA's options page offers these sizes). */
export const HTML_SIZE_PT = [8, 10, 12, 14, 18, 24, 36];

/** Exchange's defaults (`MailboxMessageConfigurationSchema`): a mailbox that never chose keeps the form's own font. */
const EXCHANGE_DEFAULT_FONT: ComposeSettings = { fontName: 'Calibri', fontSize: 3, fontColor: '#000000', fontFlags: 0, format: 'html' };

/** Exchange's `FontFlags`. */
export const FONT_BOLD = 1;
export const FONT_ITALIC = 2;
export const FONT_UNDERLINE = 4;

let cache: { client: ApiClient; prefs: Promise<ComposePrefs | null> } | null = null;
const listeners = new Set<() => void>();

export function loadComposePrefs(client: ApiClient): Promise<ComposePrefs | null> {
  if (!cache || cache.client !== client) {
    const api = new SettingsApi(client);
    const prefs = Promise.all([api.page('signature'), api.page('compose')]).then(
      ([signature, font]) => ({ signature, font }),
      () => null,
    );
    cache = { client, prefs };
  }
  return cache.prefs;
}

/** After the settings changed: the next form reads them again. */
export function invalidateComposePrefs(): void {
  cache = null;
  listeners.forEach((l) => l());
}

/** The prefs, `undefined` while they load, `null` when they could not be read (no signature then). */
export function useComposePrefs(): ComposePrefs | null | undefined {
  const client = useApi();
  const [prefs, setPrefs] = useState<ComposePrefs | null | undefined>(undefined);
  const [version, setVersion] = useState(0);
  useEffect(() => {
    const l = () => setVersion((v) => v + 1);
    listeners.add(l);
    return () => void listeners.delete(l);
  }, []);
  useEffect(() => {
    let live = true;
    loadComposePrefs(client).then((p) => live && setPrefs(p));
    return () => {
      live = false;
    };
  }, [client, version]);
  return prefs;
}

function pt(size: number): number {
  return size >= 1 && size <= 7 ? HTML_SIZE_PT[size - 1] : Math.min(Math.max(size, 1), 72);
}

/** The style of the first line of a new message, or null for the form's own default. */
export function fontStyle(font: ComposeSettings | undefined): string | null {
  if (!font) return null;
  const same = font.fontName === EXCHANGE_DEFAULT_FONT.fontName && font.fontSize === EXCHANGE_DEFAULT_FONT.fontSize && font.fontColor.toUpperCase() === EXCHANGE_DEFAULT_FONT.fontColor && (font.fontFlags ?? 0) === 0;
  if (same) return null;
  const name = font.fontName.replace(/["<>;{}]/g, '').trim();
  const color = /^#[0-9a-f]{6}$/i.test(font.fontColor) && font.fontColor.toUpperCase() !== '#000000' ? ` color: ${font.fontColor};` : '';
  const flags = font.fontFlags ?? 0;
  const look = `${flags & FONT_BOLD ? ' font-weight: bold;' : ''}${flags & FONT_ITALIC ? ' font-style: italic;' : ''}${flags & FONT_UNDERLINE ? ' text-decoration: underline;' : ''}`;
  return `font-family: ${name ? `"${name}"` : 'inherit'}; font-size: ${pt(font.fontSize)}pt;${color}${look}`;
}

function signatureBlock(html: string): string {
  return `<div><br></div><div id="Signature">${html}</div>`;
}

/**
 * The body of a new message: the empty first line (in the default font) and the signature when "Automatically
 * include my signature on new messages" is on. `base` is the form's own empty body.
 */
export function newMessageBody(base: string, prefs: ComposePrefs | null | undefined): string {
  let body = base;
  const style = fontStyle(prefs?.font);
  if (style) body = `<div style='${style}'><br></div>`;
  const sig = prefs?.signature;
  if (sig?.autoAddOnNew && sig.html.trim()) body += signatureBlock(sig.html);
  return body;
}

/**
 * A reply's or forward's body with the signature, when "... on messages I forward or reply to" is on: above the
 * quoted original, where Outlook puts it (before `appendonsend`). `null` when nothing is added.
 */
export function answerBody(html: string, prefs: ComposePrefs | null | undefined): string | null {
  const sig = prefs?.signature;
  if (!sig?.autoAddOnReply || !sig.html.trim()) return null;
  const at = html.search(/<div id="appendonsend">/i);
  if (at < 0) return signatureBlock(sig.html) + html;
  return html.slice(0, at) + signatureBlock(sig.html) + html.slice(at);
}
