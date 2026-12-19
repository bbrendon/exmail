import { describe, expect, it } from 'vitest';
import { FRAME_CSP, bodyDocument, escapeHtml } from './body';

const style = { dark: false, fontFamily: 'Segoe UI' };

describe('bodyDocument', () => {
  it('escapes plain text and keeps its line breaks', () => {
    const doc = bodyDocument({ contentType: 'text', content: '<script>alert(1)</script>\nline 2 & "q"' }, style);
    expect(doc).not.toContain('<script>');
    expect(doc).toContain('&lt;script&gt;alert(1)&lt;/script&gt;\nline 2 &amp; &quot;q&quot;');
    expect(doc).toContain('white-space:pre-wrap');
  });

  it('puts the filtered HTML in a document with its own CSP and links to new windows', () => {
    const doc = bodyDocument({ contentType: 'html', content: '<p>Hi <b>there</b></p>' }, style);
    expect(doc).toContain('<body><p>Hi <b>there</b></p></body>');
    expect(doc).toContain(`content="${FRAME_CSP}"`);
    expect(FRAME_CSP).toContain("script-src 'none'");
    expect(FRAME_CSP).toContain('img-src data:');
    expect(doc).toContain('<base target="_blank">');
  });

  it('follows the theme', () => {
    expect(bodyDocument({ contentType: 'text', content: '' }, { ...style, dark: true })).toContain('color-scheme:dark');
    expect(bodyDocument({ contentType: 'text', content: '' }, style)).toContain('color-scheme:light');
  });

  it('escapes every HTML special character', () => {
    expect(escapeHtml(`<a href="x" title='y'>&</a>`)).toBe('&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;&lt;/a&gt;');
  });
});
