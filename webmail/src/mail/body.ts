// The document of the reading pane's sandboxed iframe (srcdoc). The body column starts 79px into the pane and keeps
// 49px on the right (analysis/95-webmail.md §2.5). The server already filtered HTML bodies (no scripts,
// handlers, active content, external images); the frame adds its own CSP and runs without scripts anyway.

import type { Message } from '../api/types';

export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string);
}

/** Defence in depth inside the frame: nothing loads but the message's own (data:) images, and no script runs. */
export const FRAME_CSP = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; script-src 'none'; form-action 'none'";

export interface FrameStyle {
  dark: boolean;
  fontFamily: string;
  /** The body's padding (default: the reading pane's body column). */
  padding?: string;
}

/** The whole `srcdoc` of a message body. Plain text is escaped and keeps its line breaks. */
export function bodyDocument(body: Message['body'], style: FrameStyle): string {
  const content = body.contentType === 'html' ? body.content : `<div class="x-text">${escapeHtml(body.content)}</div>`;
  const colors = style.dark ? 'color:#ffffff;background:#292929' : 'color:#242424;background:#ffffff';
  const link = style.dark ? '#479ef5' : '#0f6cbd';
  return [
    '<!DOCTYPE html><html><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="${FRAME_CSP}">`,
    '<base target="_blank">',
    `<style>html{color-scheme:${style.dark ? 'dark' : 'light'}}body{margin:0;padding:${style.padding ?? '4px 49px 20px 79px'};${colors};font-family:${style.fontFamily};font-size:15px;line-height:normal;overflow-wrap:anywhere}`,
    `a{color:${link}}img{max-width:100%;height:auto}.x-text{white-space:pre-wrap}table{max-width:100%}@media (max-width:480px){body{padding:4px 16px 16px}}</style>`,
    '</head><body>',
    content,
    '</body></html>',
  ].join('');
}
