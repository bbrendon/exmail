import { describe, expect, it } from 'vitest';
import { pasteHtml } from './paste';

const SRC = '<p style="color:red"><font face="Arial" size="4">Hello <b>big</b></font> <span style="x:y">world</span></p><script>alert(1)</script>';

describe('paste options', () => {
  it('keeps the source formatting, cleaned', () => {
    const h = pasteHtml('source', SRC, 'Hello big world');
    expect(h).toContain('color:red');
    expect(h).not.toContain('script');
  });
  it('merges: structure and emphasis stay, source look goes', () => {
    const h = pasteHtml('merge', SRC, '');
    expect(h).toContain('<b>big</b>');
    expect(h).not.toMatch(/style=|face=|<font/);
  });
  it('keeps text only, and falls back to text without HTML', () => {
    expect(pasteHtml('text', SRC, 'a <b>\nc')).toBe('a &lt;b&gt;<br>c');
    expect(pasteHtml('source', '', 'x\ny')).toBe('x<br>y');
  });
});
