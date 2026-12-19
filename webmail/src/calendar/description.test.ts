import { describe, expect, it } from 'vitest';
import { cleanHtml, safeLink, textToHtml } from './DescriptionEditor';

describe('description editor', () => {
  it('shows a text body as HTML without markup of its own', () => {
    expect(textToHtml('a <b> & c\nnext')).toBe('a &lt;b&gt; &amp; c<br>next');
  });
  it('takes only web and mail links', () => {
    expect(safeLink(' https://example.com/x?y=1 ')).toBe('https://example.com/x?y=1');
    expect(safeLink('mailto:a@b.c')).toBe('mailto:a@b.c');
    expect(safeLink('javascript:alert(1)')).toBeNull();
    expect(safeLink('https://a b')).toBeNull();
  });
  it('reduces a foreign HTML body to formatting tags without attributes', () => {
    const html = '<html><head><style>p{}</style></head><body onload="x()"><p style="c" onclick="x()">Hi <b>you</b><script>alert(1)</script></p><table><tr><td>cell</td></tr></table><a href="javascript:x()">bad</a> <a href="https://e.com/?a=1&amp;b=2">ok</a><img src=x onerror=y()></body></html>';
    const out = cleanHtml(html);
    expect(out).toBe('<p>Hi <b>you</b></p>cell<a>bad</a> <a href="https://e.com/?a=1&amp;b=2" rel="noopener noreferrer" target="_blank">ok</a>');
    expect(cleanHtml('1 < 2 <i>x</i>')).toBe('1 &lt; 2 <i>x</i>');
  });
});
