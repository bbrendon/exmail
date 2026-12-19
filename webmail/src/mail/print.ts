// Print (Outlook's "Print" of a message): a print-friendly page of the message, its header block (subject, From, Sent,
// To, Cc, attachments) over the server-filtered body, black on white, in a hidden frame whose print() opens the
// browser's print dialog. The frame runs no script (no `allow-scripts`; the page's CSP forbids them as well); it is
// same-origin only so that this page can call its print().

import type { Message, Recipient } from '../api/types';
import { FRAME_CSP, escapeHtml } from './body';
import { formatFullDate, formatSize, senderName } from './messageList';

function people(list: Recipient[]): string {
  return list.map((r) => (r.emailAddress.name ? `${r.emailAddress.name} <${r.emailAddress.address}>` : r.emailAddress.address)).join('; ');
}

/** The whole print document. */
export function printDocument(m: Message, fontFamily: string, locale?: string): string {
  const row = (label: string, value: string) => (value ? `<tr><th>${escapeHtml(label)}</th><td>${escapeHtml(value)}</td></tr>` : '');
  const from = m.from ? (m.from.emailAddress.name ? `${m.from.emailAddress.name} <${m.from.emailAddress.address}>` : m.from.emailAddress.address) : senderName(m);
  const body = m.body.contentType === 'html' ? m.body.content : `<div class="x-text">${escapeHtml(m.body.content)}</div>`;
  const atts = m.attachments.map((a) => `${a.name} (${formatSize(a.size)})`).join('; ');
  return [
    '<!DOCTYPE html><html><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="${FRAME_CSP}">`,
    `<title>${escapeHtml(m.subject || '(No subject)')}</title>`,
    `<style>html{color-scheme:light}body{margin:24px;color:#000;background:#fff;font-family:${fontFamily};font-size:14px}`,
    'h1{font-size:20px;font-weight:600;margin:0 0 12px}table.h{border-collapse:collapse;margin-bottom:16px;font-size:13px}',
    'table.h th{text-align:left;padding:2px 12px 2px 0;vertical-align:top;font-weight:600;white-space:nowrap}table.h td{padding:2px 0}',
    'hr{border:none;border-top:1px solid #999;margin:0 0 16px}img{max-width:100%;height:auto}.x-text{white-space:pre-wrap}</style>',
    '</head><body>',
    `<h1>${escapeHtml(m.subject || '(No subject)')}</h1>`,
    '<table class="h">',
    row('From:', from),
    row('Sent:', formatFullDate(new Date(m.sentDateTime ?? m.receivedDateTime), locale)),
    row('To:', people(m.toRecipients)),
    row('Cc:', people(m.ccRecipients)),
    row('Attachments:', atts),
    '</table><hr>',
    body,
    '</body></html>',
  ].join('');
}

/** Opens the browser's print dialog for the message. Resolves when print() was called. */
export function printMessage(m: Message, fontFamily: string): Promise<void> {
  document.querySelectorAll('iframe[data-print-frame]').forEach((f) => f.remove());
  const frame = document.createElement('iframe');
  frame.setAttribute('sandbox', 'allow-same-origin allow-modals');
  frame.setAttribute('data-print-frame', '');
  frame.setAttribute('data-testid', 'print-frame');
  frame.setAttribute('aria-hidden', 'true');
  frame.title = 'Print';
  Object.assign(frame.style, { position: 'fixed', right: '0', bottom: '0', width: '0', height: '0', border: '0', visibility: 'hidden' });
  return new Promise((resolve) => {
    frame.addEventListener(
      'load',
      () => {
        frame.contentWindow?.focus();
        frame.contentWindow?.print();
        frame.setAttribute('data-printed', 'true');
        resolve();
      },
      { once: true },
    );
    frame.srcdoc = printDocument(m, fontFamily);
    document.body.appendChild(frame);
  });
}
