// What Settings > Mail > Compose gives the compose form besides the font (settings/compose.ts): a new message in the plain text
// format. is saved as text, and a paste keeps what
// "Pasting from emails and calendar / other apps / documents" says (365 `jX4nj`, `sEEIsd`, `iSOsFe`).

import { localPrefs, type PasteDefault } from '../../settings/local';

const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' };

/** The text of the editor's HTML: one line per block or <br>, entities decoded, scripts and styles dropped. */
export function htmlToPlainText(html: string): string {
  const BLOCK = 'address|article|blockquote|div|dl|fieldset|footer|form|h[1-6]|header|hr|ol|p|pre|section|table|tr|ul';
  return html
    .replace(/<(script|style|head)\b[\s\S]*?<\/\1\s*>/gi, '')
    .replace(/[\r\n\t ]+/g, ' ')
    .replace(/<a\b[^>]*?href=["']((?:https?:|mailto:)[^"']*)["'][^>]*>([\s\S]*?)<\/a\s*>/gi, (_m, href: string, text: string) => (text.replace(/<[^>]*>/g, '').trim() === href.replace(/^mailto:/i, '') || text.replace(/<[^>]*>/g, '').trim() === href ? text : `${text} \uE000${href}\uE001`))
    .replace(/<br\b[^>]*>/gi, '\n')
    .replace(/<li\b[^>]*>/gi, '\n* ')
    .replace(new RegExp(`</?(?:${BLOCK})\\b[^>]*>`, 'gi'), '\n')
    .replace(/<[^>]*>/g, '')
    .replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e: string) => {
      if (e[0] === '#') {
        const n = e[1].toLowerCase() === 'x' ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
        return Number.isFinite(n) && n > 0 && n < 0x110000 ? String.fromCodePoint(n) : m;
      }
      return ENTITIES[e.toLowerCase()] ?? m;
    })
    .replace(/\uE000/g, '<')
    .replace(/\uE001/g, '>')
    .replace(/\u00a0/g, ' ')
    .replace(/[ \t]+\n/g, '\n')
    .replace(/\n[ ]+/g, '\n')
    .replace(/\n{2,}(?=\* )/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

let lastCopy: string | null = null;
if (typeof document !== 'undefined') {
  // A copy inside this page (the calendar, the list) is "from emails and calendar"; the reading pane is a sandboxed frame whose
  // copies the page does not see, so its HTML is recognised by what Outlook leaves in it.
  const note = () => {
    lastCopy = (document.getSelection()?.toString() ?? '').replace(/\s+/g, ' ').trim() || null;
  };
  document.addEventListener('copy', note, true);
  document.addEventListener('cut', note, true);
}

export type PasteSource = 'email' | 'document' | 'app';

/** Where clipboard content came from, by its HTML. */
export function pasteSource(html: string, text: string, copiedHere: string | null = lastCopy): PasteSource {
  if (/urn:schemas-microsoft-com:office|ProgId content=(?:"?)(?:Word|Excel|PowerPoint)|mso-|class="?Mso/i.test(html)) return 'document';
  const flat = text.replace(/\s+/g, ' ').trim();
  if ((copiedHere !== null && flat !== '' && flat === copiedHere) || /divRplyFwdMsg|OutlookMessageHeader|x_MsoNormal|class="?x_/i.test(html)) return 'email';
  return 'app';
}

/** The paste mode to start with for this clipboard (the setting of its source). */
export function defaultPasteMode(html: string, text: string, prefs = localPrefs()): PasteDefault {
  if (!html.trim()) return 'text';
  const s = pasteSource(html, text);
  return s === 'email' ? prefs.pasteFromEmail : s === 'document' ? prefs.pasteFromDocs : prefs.pasteFromApps;
}
