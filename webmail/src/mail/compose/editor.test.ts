import { describe, expect, it } from 'vitest';
import { applyCharFormat, charFormatOf, sanitizePastedHtml, setFontName, textToEditorHtml, withSignature, COMMANDS, commandStates, dataUri, isBodyEmpty, linkHtml, newBodyHtml, newContentId, normalizeUrl, runCommand, setColor, setFontSize, type EditorCommand, type ExecDoc } from './editor';

function fakeDoc(states: Record<string, boolean> = {}) {
  const calls: [string, string | undefined][] = [];
  const doc: ExecDoc = {
    execCommand(c: string, _ui?: boolean, v?: string) {
      calls.push([c, v]);
      return true;
    },
    queryCommandState: (c: string) => states[c] ?? false,
  };
  return { doc, calls };
}

describe('editor commands', () => {
  it('maps each command to the browser command, with CSS styling on', () => {
    const expected: Record<EditorCommand, string> = {
      bold: 'bold',
      italic: 'italic',
      underline: 'underline',
      strikethrough: 'strikeThrough',
      subscript: 'subscript',
      superscript: 'superscript',
      bullets: 'insertUnorderedList',
      numbering: 'insertOrderedList',
      outdent: 'outdent',
      indent: 'indent',
      alignLeft: 'justifyLeft',
      alignCenter: 'justifyCenter',
      alignRight: 'justifyRight',
      justify: 'justifyFull',
      clearFormatting: 'removeFormat',
      undo: 'undo',
      redo: 'redo',
    };
    for (const [cmd, exec] of Object.entries(expected) as [EditorCommand, string][]) {
      const { doc, calls } = fakeDoc();
      runCommand(doc, cmd);
      expect(calls[0]).toEqual(['styleWithCSS', 'true']);
      expect(calls[1][0]).toBe(exec);
    }
  });

  it('clear formatting also removes links and highlight', () => {
    const { doc, calls } = fakeDoc();
    runCommand(doc, 'clearFormatting');
    expect(calls.map((c) => c[0])).toEqual(['styleWithCSS', 'removeFormat', 'unlink', 'hiliteColor']);
    expect(calls[3][1]).toBe('transparent');
  });

  it('reports toggle states', () => {
    const { doc } = fakeDoc({ bold: true, insertOrderedList: true });
    const s = commandStates(doc);
    expect(s.bold).toBe(true);
    expect(s.numbering).toBe(true);
    expect(s.italic).toBe(false);
    expect('undo' in s).toBe(false);
    expect(COMMANDS.bold.label).toBe('Bold');
  });

  it('colours with CSS spans', () => {
    const { doc, calls } = fakeDoc();
    setColor(doc, 'font', '#FF0000');
    setColor(doc, 'highlight', '#FFFF00');
    expect(calls).toEqual([
      ['styleWithCSS', 'true'],
      ['foreColor', '#FF0000'],
      ['styleWithCSS', 'true'],
      ['hiliteColor', '#FFFF00'],
    ]);
  });

  it('sets a point size through the legacy size 7 mark, which then becomes a span', () => {
    const { doc, calls } = fakeDoc();
    // A stand-in for the editor element: one marked <font>.
    const kids: string[] = ['text'];
    const children: unknown[] = [];
    const span = {
      style: {} as Record<string, string>,
      children,
      appendChild: (c: unknown) => {
        kids.shift();
        children.push(c);
      },
    };
    let replaced: unknown = null;
    const font = {
      ownerDocument: { createElement: () => span },
      get firstChild() {
        return kids[0];
      },
      replaceWith: (n: unknown) => {
        replaced = n;
      },
    };
    const root = { querySelectorAll: (sel: string) => (sel === 'font[size="7"]' ? [font] : []) } as unknown as ParentNode;
    setFontSize(doc, root, 14);
    expect(calls).toEqual([
      ['styleWithCSS', 'false'],
      ['fontSize', '7'],
      ['styleWithCSS', 'true'],
    ]);
    expect(span.style.fontSize).toBe('14pt');
    expect(span.children).toEqual(['text']);
    expect(replaced).toBe(span);
  });
});

describe('links and body helpers', () => {
  it('accepts web, mail and phone links and refuses scripts', () => {
    expect(normalizeUrl('example.com/a?b=1')).toBe('https://example.com/a?b=1');
    expect(normalizeUrl(' https://contoso.com ')).toBe('https://contoso.com');
    expect(normalizeUrl('http://x.org')).toBe('http://x.org');
    expect(normalizeUrl('bob@example.com')).toBe('mailto:bob@example.com');
    expect(normalizeUrl('mailto:a@b.c')).toBe('mailto:a@b.c');
    expect(normalizeUrl('tel:+123')).toBe('tel:+123');
    for (const bad of ['javascript:alert(1)', 'JavaScript:x', 'data:text/html,x', 'vbscript:x', 'https://', 'a b.com', '', 'nodot']) expect(normalizeUrl(bad)).toBeNull();
  });

  it('escapes link HTML', () => {
    expect(linkHtml('https://x.org/?a=1&b="2"', '<me>')).toBe('<a href="https://x.org/?a=1&amp;b=&quot;2&quot;">&lt;me&gt;</a>');
    expect(linkHtml('https://x.org', '')).toBe('<a href="https://x.org">https://x.org</a>');
  });

  it('knows an empty body', () => {
    expect(isBodyEmpty(newBodyHtml())).toBe(true);
    expect(isBodyEmpty('<div>&nbsp;</div><p> </p>')).toBe(true);
    expect(isBodyEmpty('<div>Hi</div>')).toBe(false);
    expect(isBodyEmpty('<img src="data:image/png;base64,AA==">')).toBe(false);
  });

  it('makes content ids and data URIs like the server', () => {
    expect(newContentId(() => 0.5)).toMatch(/^image[0-9a-z]+$/);
    expect(dataUri('image/png', 'AAAA')).toBe('data:image/png;base64,AAAA');
  });
});

describe('font family, format painter, signature, paste', () => {
  it('sets the font family as a CSS span and strips quote characters', () => {
    const { doc, calls } = fakeDoc();
    setFontName(doc, 'Times "New" Roman');
    expect(calls).toEqual([['styleWithCSS', 'true'], ['fontName', 'Times New Roman']]);
  });

  it('copies the character format of an element and applies only the toggles that differ', () => {
    const f = charFormatOf({ fontFamily: '"Segoe UI", sans-serif', fontSize: '16px', color: 'rgb(0, 0, 0)', fontWeight: '700', fontStyle: 'normal', textDecorationLine: 'underline' });
    expect(f).toEqual({ fontName: 'Segoe UI', fontSize: 12, color: 'rgb(0, 0, 0)', bold: true, italic: false, underline: true });
    const { doc, calls } = fakeDoc();
    applyCharFormat(doc, null, f, { bold: true, italic: true, underline: false });
    const names = calls.map((c) => c[0]);
    expect(names).toContain('fontName');
    expect(calls.filter((c) => c[0] === 'bold')).toHaveLength(0);
    expect(calls.filter((c) => c[0] === 'italic')).toHaveLength(1);
    expect(calls.filter((c) => c[0] === 'underline')).toHaveLength(1);
  });

  it('inserts the signature above the quoted original, and replaces it when inserted again', () => {
    const body = '<div>Hi</div><div id="appendonsend"></div><div>quoted</div>';
    const once = withSignature(body, '<b>Ann</b>');
    expect(once).toBe('<div>Hi</div><div><br></div><div id="Signature"><b>Ann</b></div><div id="appendonsend"></div><div>quoted</div>');
    const twice = withSignature(once, '<i>Bob</i>');
    expect(twice).toBe('<div>Hi</div><div><br></div><div id="Signature"><i>Bob</i></div><div id="appendonsend"></div><div>quoted</div>');
    expect(withSignature('<div>x</div>', 's')).toBe('<div>x</div><div><br></div><div id="Signature">s</div>');
    // Text typed after the signature stays, nested blocks inside the signature are replaced with it.
    expect(withSignature('<div id="Signature"><div>a</div></div><div>after</div>', 'n')).toBe('<div><br></div><div id="Signature">n</div><div>after</div>');
  });

  it('keeps formatting of pasted HTML but not scripts, handlers or unsafe links', () => {
    const dirty = '<p style="color:red">a <b>b</b><script>alert(1)</script><img src="x" onerror="alert(1)"><a href="javascript:alert(1)">l</a><span style="background:url(http://x)">s</span><img src="data:image/png;base64,AA=="></p>';
    const out = sanitizePastedHtml(dirty);
    expect(out).toBe('<p style="color:red">a <b>b</b><img><a>l</a><span>s</span><img src="data:image/png;base64,AA=="></p>');
    expect(textToEditorHtml('a<b>\r\nc')).toBe('a&lt;b&gt;<br>c');
  });
});
