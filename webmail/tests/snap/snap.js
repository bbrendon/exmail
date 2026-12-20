// UI snapshot for the 365 vs /mail/ comparison. Paste the whole file into javascript_tool, then call
//   snap('<scenario>', '<scope>')
// scope: 'ribbon' | 'menu' | 'dialog' | 'page' | a CSS selector. Returns a compact JSON string.
// Records only UI structure (roles, names, labels, geometry, fonts, colours). Mail content is masked: anything inside
// the message list, reading pane body or folder tree is reported by role and geometry only, with its text replaced.
(() => {
  const ROLES = new Set(['button', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'tab', 'checkbox', 'radio', 'combobox',
    'textbox', 'searchbox', 'heading', 'option', 'switch', 'link', 'treeitem', 'spinbutton', 'slider', 'separator', 'listbox']);
  const MASK = '[role="listbox"][aria-label*="essage" i], [data-app-section="MessageList"], [aria-label="Message body" i], ' +
    '[data-app-section="ReadingPane"] [role="document"], [role="tree"] [role="treeitem"] [role="treeitem"]';
  const roleOf = (e) => e.getAttribute('role') || ({ BUTTON: 'button', A: e.href ? 'link' : '', INPUT: ({ checkbox: 'checkbox', radio: 'radio', search: 'searchbox' })[e.type] || 'textbox', SELECT: 'combobox', TEXTAREA: 'textbox', H1: 'heading', H2: 'heading', H3: 'heading', H4: 'heading', HR: 'separator' })[e.tagName] || '';
  const vis = (e) => { const r = e.getBoundingClientRect(); if (r.width < 1 || r.height < 1) return false; const s = getComputedStyle(e); return s.visibility !== 'hidden' && s.display !== 'none' && +s.opacity > 0.05; };
  const txt = (e) => (e.innerText || e.value || '').replace(/\s+/g, ' ').trim().slice(0, 60);
  const name = (e) => (e.getAttribute('aria-label') || (e.getAttribute('aria-labelledby') || '').split(' ').map((id) => document.getElementById(id)?.innerText || '').join(' ') || txt(e) || e.getAttribute('title') || '').replace(/\s+/g, ' ').trim().slice(0, 80);
  const scopes = (sc) => {
    if (sc === 'menu') return [...document.querySelectorAll('[role="menu"]')].filter(vis);
    if (sc === 'dialog') return [...document.querySelectorAll('[role="dialog"], [role="alertdialog"]')].filter(vis).slice(-1);
    if (sc === 'ribbon') return [...document.querySelectorAll('[role="region"][aria-label*="ibbon" i], #RibbonRoot, [data-app-section="Ribbon"], [role="toolbar"]')].filter(vis).slice(0, 1);
    if (sc === 'page') return [document.body];
    return [...document.querySelectorAll(sc)].filter(vis);
  };
  window.snap = (scenario, sc) => {
    const roots = scopes(sc);
    if (!roots.length) return JSON.stringify({ scenario, error: 'scope not found: ' + sc });
    const out = [];
    roots.forEach((root, ri) => {
      const rr = root.getBoundingClientRect();
      out.push({ root: ri, role: roleOf(root) || root.tagName.toLowerCase(), name: name(root).slice(0, 40), box: [rr.x, rr.y, rr.width, rr.height].map(Math.round) });
      for (const e of root.querySelectorAll('*')) {
        const role = roleOf(e);
        if (!ROLES.has(role) || !vis(e)) continue;
        const r = e.getBoundingClientRect();
        const s = getComputedStyle(e);
        const masked = !!e.closest(MASK);
        const icon = e.querySelector('svg, i[data-icon-name], i[class*="icon" i], img');
        const ib = icon && icon.getBoundingClientRect();
        // the chevron, if any: the last small svg/i (<=16px) after the first icon
        const ch = [...e.querySelectorAll('svg, i')].filter((x) => x !== icon && x.getBoundingClientRect().width <= 16 && x.getBoundingClientRect().width > 0).pop();
        const cb = ch && ch.getBoundingClientRect();
        const lab = [...e.querySelectorAll('span, div, label')].find((x) => !x.children.length && x.textContent.trim() && vis(x));
        const lb = lab && lab.getBoundingClientRect();
        out.push({
          root: ri, role,
          name: masked ? '[masked]' : name(e),
          text: masked ? '' : txt(e),
          dx: Math.round(r.x - rr.x), dy: Math.round(r.y - rr.y), w: Math.round(r.width), h: Math.round(r.height),
          fs: s.fontSize, fw: s.fontWeight, color: s.color, bg: s.backgroundColor === 'rgba(0, 0, 0, 0)' ? '' : s.backgroundColor,
          disabled: e.getAttribute('aria-disabled') === 'true' || e.disabled || undefined,
          checked: e.getAttribute('aria-checked') || e.getAttribute('aria-selected') || e.getAttribute('aria-pressed') || undefined,
          haspopup: e.getAttribute('aria-haspopup') || undefined,
          expanded: e.getAttribute('aria-expanded') || undefined,
          icon: ib ? [Math.round(ib.x - r.x), Math.round(ib.y - r.y), Math.round(ib.width), Math.round(ib.height)] : undefined,
          chevron: cb ? [Math.round(cb.x - r.x), Math.round(cb.y - r.y), Math.round(cb.width), Math.round(cb.height)] : undefined,
          label: lb && !masked ? [Math.round(lb.x - r.x), Math.round(lb.y - r.y), Math.round(lb.width), Math.round(lb.height), getComputedStyle(lab).fontSize] : undefined,
        });
        if (out.length > 400) break;
      }
    });
    return JSON.stringify({ scenario, url: location.host, viewport: [innerWidth, innerHeight], at: new Date().toISOString(), items: out });
  };
  return 'snap() ready';
})();
