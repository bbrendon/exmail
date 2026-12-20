import { describe, expect, it } from 'vitest';
import { DEFAULT_LOCAL_PREFS } from '../../settings/local';
import { defaultPasteMode, htmlToPlainText, pasteSource } from './composeDefaults';

describe('plain text format', () => {
  it('writes one line per block and keeps blank lines between paragraphs', () => {
    expect(htmlToPlainText('<div>Hello<br>there</div><div><br></div><div>Bye &amp; thanks</div>')).toBe('Hello\nthere\n\nBye & thanks');
  });
  it('names a link whose text is not its address and lists items', () => {
    expect(htmlToPlainText('<p>See <a href="https://example.com/x">the page</a></p><ul><li>a</li><li>b</li></ul>')).toBe('See the page <https://example.com/x>\n* a\n* b');
  });
  it('drops scripts and styles', () => {
    expect(htmlToPlainText('<style>p{}</style><p>x</p><script>y()</script>')).toBe('x');
  });
});

describe('paste defaults by source', () => {
  it('knows documents, mail and other apps', () => {
    expect(pasteSource('<p class=MsoNormal>x</p>', 'x', null)).toBe('document');
    expect(pasteSource('<div id="divRplyFwdMsg">x</div>', 'x', null)).toBe('email');
    expect(pasteSource('<b>x</b>', 'x', null)).toBe('app');
    expect(pasteSource('<b>x</b>', ' x ', 'x')).toBe('email');
  });
  it('uses the setting of the source, and text when there is no HTML', () => {
    const p = { ...DEFAULT_LOCAL_PREFS, pasteFromApps: 'text' as const, pasteFromDocs: 'merge' as const };
    expect(defaultPasteMode('<b>x</b>', 'x', p)).toBe('text');
    expect(defaultPasteMode('<p class=MsoNormal>x</p>', 'x', p)).toBe('merge');
    expect(defaultPasteMode('', 'x', p)).toBe('text');
  });
});
