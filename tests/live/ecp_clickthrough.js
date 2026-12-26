// Driven by ecp_clickthrough.py, one process per part, each with its own exmail and data.
// (environment: ECP_SERVER, ECP_OUT, ECP_WHO, ECP_COOKIES, ECP_EXMAIL, ECP_CONFIG, ECP_LOG, ECP_PART, ECP_SHARD, ECP_BUDGET)
//   node ecp_clickthrough.js crawl    every page of the navigation, its rows, toolbar, menus, pane links and dialogs
//   node ecp_clickthrough.js connect  whole-mailbox Delete and Disable, "Connect a mailbox" (ecp_clickthrough_connect.js)
//   node ecp_clickthrough.js flows    dialogs opened from a details pane or a properties page, saved unchanged: nothing may change
//   node ecp_clickthrough.js toggles  the Enable/Disable links of the mailbox details pane, checked in the store
//   node ecp_clickthrough.js mobile   mobile > mobile device access: a new rule with the pickers, a quarantined device allowed
//   node ecp_clickthrough.js crud     create, edit and delete objects with the pages' own buttons, checked by cmdlet
// Nothing waits a fixed time: every wait is for an element, a window or the end of the requests.
// Prints one line per failure; exit status 1 when there is a finding that `EXPECTED` does not name.
// Needs Node 22+ (fetch, WebSocket, node:sqlite) and /usr/bin/chromium. ECP_ONLY=<regex> limits crawl and crud.
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const { DatabaseSync } = require('node:sqlite');

// The browser uses the default port: the details pane's frame answers its parent at an origin without a port
// (`SDOPropertySheet.set_Results`), which the browser drops for any other.
const base = 'https://mail.example.com';
const { ECP_SERVER: server, ECP_OUT: out, ECP_WHO: who = 'admin', ECP_EXMAIL: exmail, ECP_CONFIG: config, ECP_LOG: serverLog } = process.env;
const mode = process.argv[2];
const part = process.env.ECP_PART || mode;
const [shard, shards] = (process.env.ECP_SHARD || '0/1').split('/').map(Number);
const deadline = Date.now() + Number(process.env.ECP_BUDGET || 900) * 1000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const prof = `${out}/chrome-${part}`;
let port = 0;

// Findings that are Exchange's own behaviour, with the reason. Everything else fails the run.
const EXPECTED = [
  // [page, action, result, reason]
  [/EditOwaMailboxFeature/, /^open$/, /shows no value/, 'the mailbox has no OWA mailbox policy, as a new mailbox of the lab has none'],
  [/(myorg|myself)\.aspx/, /^load$/, /empty pane/, "an empty page on the lab too (`<body />`): the navigation's top node"],
  [/NewPublicFolderMailbox/, /Organizational unit/, /message box:.*select an organizational unit/, "the unit picker is a dialog in the page (`ModalDlg OUPicker`) and lists the tree"],
  [/MobileDevices\.slab/, /^Start Logging$/, /message box: information.*retrieve a log/, "Exchange asks first: `StartLogging` of `MobileDevices.ascx` has `SingleSelectionConfirmMessage` with `ConfirmDialogType=\"Information\"`"],
  [/PublicFolders\.slab/, /^columns$/, /PublicFoldersListView/, "Exchange's own: \`PublicFolderColumnHeader\` passes its width as a string, so list.js adds \"45\" + 15 + 15 + 25 as text; the lab's page lays its header out the same in the same browser"],
];
const expected = (f) => EXPECTED.find(([p, a, r]) => p.test(f.page) && a.test(f.action) && r.test(f.result));
const findings = [];
const visited = [];
let chrome;

// Where the server's log stood when the last step that went well ended.
let logMark = 0;
const logSize = () => { try { return fs.statSync(serverLog).size; } catch { return 0; } };

// The last error, warning or refused request the server logged since then.
function serverLine() {
  try {
    const size = logSize();
    const from = Math.max(logMark, size - 200000);
    const buf = Buffer.alloc(Math.max(size - from, 0));
    const fd = fs.openSync(serverLog, 'r');
    try { fs.readSync(fd, buf, 0, buf.length, from); } finally { fs.closeSync(fd); }
    const lines = buf.toString().replace(/\x1b\[[0-9;]*m/g, '').split('\n').filter((l) => !/ sqlx::| INFO exmail: /.test(l));
    const line = lines.filter((l) => / (ERROR|WARN) |panicked/.test(l)).pop() || lines.filter((l) => / status=[45]\d\d /.test(l)).pop();
    return line ? line.replace(/^\S+Z\s+/, '').replace(/msExchEcpCanary=[^& ]+/, '').slice(0, 300) : '-';
  } catch { return '-'; }
}

function note(page, action, result) {
  if (findings.some((f) => f.page === page && f.action === action && f.result === result)) return;
  const f = { page, action, result, server: serverLine() };
  findings.push(f);
  console.log(`${expected(f) ? 'KNOWN' : 'FAIL'} ${part} | ${page} | ${action} | ${result.replace(/\s+/g, ' ')} | server: ${f.server}`);
}

const targets = async () => (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).filter((t) => t.type === 'page');
const closeTarget = (id) => fetch(`http://127.0.0.1:${port}/json/close/${id}`).catch(() => {});

// Polls until `what` yields something; null when it did not within `ms`.
async function until(what, ms = 45000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await what();
    if (v) return v;
    if (Date.now() > end) return null;
    await sleep(150);
  }
}

// One page: its own error, HTTP and dialog log, and the requests still in flight.
async function attach(target) {
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let id = 0;
  const waiting = {};
  const page = { id: target.id, events: [], pending: new Set(), ws };
  page.send = (method, params = {}) => new Promise((resolve) => {
    const n = ++id;
    waiting[n] = resolve;
    ws.send(JSON.stringify({ id: n, method, params }));
    setTimeout(() => { if (waiting[n]) { delete waiting[n]; resolve({ timeout: true }); } }, 30000);
  });
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id) { waiting[d.id]?.(d); delete waiting[d.id]; return; }
    const p = d.params;
    if (d.method === 'Runtime.exceptionThrown') {
      page.events.push('script error: ' + (p.exceptionDetails.exception?.description || p.exceptionDetails.text).split('\n')[0].slice(0, 160));
    } else if (mode === 'edit' && d.method === 'Runtime.consoleAPICalled' && p.type === 'error') {
      page.events.push('console error: ' + p.args.map((a) => a.description || a.value).join(' ').split('\n')[0].slice(0, 160));
    } else if (d.method === 'Network.requestWillBeSent') {
      page.pending.add(p.requestId);
    } else if (d.method === 'Network.loadingFinished' || d.method === 'Network.loadingFailed') {
      page.pending.delete(p.requestId);
    } else if (d.method === 'Network.responseReceived' && p.response.status >= 400 && !p.response.url.endsWith('favicon.ico')) {
      page.events.push(`HTTP ${p.response.status} ${p.response.url.replace(base, '').split('&msExch')[0].slice(0, 160)}`);
    } else if (d.method === 'Page.javascriptDialogOpening') {
      page.events.push('javascript dialog: ' + p.message.slice(0, 160));
      page.send('Page.handleJavaScriptDialog', { accept: false });
    }
  };
  page.eval = async (expression) => {
    const r = await page.send('Runtime.evaluate', { returnByValue: true, awaitPromise: true, userGesture: true, expression });
    if (!r.result || r.result.exceptionDetails) return null;
    return r.result.result.value;
  };
  await page.send('Runtime.enable');
  await page.send('Page.enable');
  await page.send('Network.enable');
  return page;
}

// Is a document of the page still loading, a request in flight or a "Please wait" up?
const BUSY = `(() => { const docs = [document];
  for (let i = 0; i < docs.length; i++) for (const f of docs[i].querySelectorAll('iframe')) { try { if (f.contentDocument && f.offsetParent) docs.push(f.contentDocument); } catch (e) {} }
  return docs.some((d) => d.readyState !== 'complete' || [...d.querySelectorAll('.loadingDetails')].some((e) => e.offsetParent)
    || [...d.querySelectorAll('span, div')].some((e) => e.offsetParent && e.children.length === 0 && /^Please wait/.test(e.textContent.trim()))); })()`;
const busy = async (page) => page.pending.size > 0 || (await page.eval(BUSY)) !== false;

// Until nothing is left to load, seen several times in a row (a request may start the next one).
async function settle(page, max = 45000) {
  let quiet = 0;
  return until(async () => { quiet = (await busy(page)) ? 0 : quiet + 1; return quiet >= 4; }, max);
}

// Functions installed in every document: visible elements of the page and its same-origin frames.
const HELPERS = `
window.__all = (sel) => {
  const docs = [document];
  for (let i = 0; i < docs.length; i++) for (const f of docs[i].querySelectorAll('iframe')) { try { if (f.contentDocument && f.offsetParent) docs.push(f.contentDocument); } catch (e) {} }
  return docs.flatMap((d) => [...d.querySelectorAll(sel)]).filter((e) => e.offsetParent || e.getClientRects().length);
};
window.__label = (e) => (e.getAttribute('title') || e.textContent.trim() || e.getAttribute('aria-label') || e.querySelector('img')?.alt || e.id || '').replace(/\\s+/g, ' ').slice(0, 60);
window.__click = (e) => { for (const k of ['mousedown', 'mouseup']) e.dispatchEvent(new MouseEvent(k, { bubbles: true })); e.click(); };
window.__modal = () => __all('.ModalDlg, [role=alertdialog], [role=dialog]').filter((d) => d.textContent.trim())[0];
window.__toolbar = () => __all('[class*=ToolBar] a, [class*=Toolbar] a, [class*=ToolBar] [role=button]').filter((a) => !/disabled/i.test(a.className + (a.getAttribute('aria-disabled') || '') + a.parentElement.className) && !/help/i.test(__label(a)));
window.__panelinks = () => __all('a').filter((a) => (a.getAttribute('href') || '#') === '#' && !a.closest('[class*=ToolBar], [class*=Toolbar], [class*=ListView] table, [class*=Menu], [class*=tab i], [class*=nav i]') && a.textContent.trim());
window.__rows = () => __all('[class*=ListView] tbody tr, [class*=ListView] li').filter((r) => r.textContent.trim() && !r.querySelector('th'));
// (not the fields hidden from screen readers: the editor of Exchange's \`richtexteditor.js\` appends an offscreen
// \`aria-hidden\` input to the body to move the focus with)
// The lists whose header cells do not start where the cells of their first row do (\`_headerTable\` over \`_contentTable\`).
window.__misaligned = () => __all('[id$=_headerTable]').flatMap((h) => {
  const body = h.ownerDocument.getElementById(h.id.replace(/_headerTable$/, '_contentTable'));
  const left = (row) => [...row.cells].filter((c) => c.getBoundingClientRect().width > 0).map((c) => Math.round(c.getBoundingClientRect().left));
  const row = body && [...body.rows].find((r) => r.cells.length === h.rows[0]?.cells.length && r.getBoundingClientRect().height > 0);
  if (!row) return [];
  const [a, b] = [left(h.rows[0]), left(row)];
  return a.length === b.length && a.every((x, i) => Math.abs(x - b[i]) <= 4) ? [] : [h.id.split('_').slice(-2)[0] + ': header at ' + a + ', data at ' + b];
});
window.__unlabelled = () => __all('input, select, textarea').filter((e) => !/^(hidden|button|submit|image)$/.test(e.type) && e.getAttribute('aria-hidden') !== 'true'
  && !e.getAttribute('aria-label') && !e.getAttribute('aria-labelledby') && !e.title && !(e.id && e.ownerDocument.querySelector('label[for="' + CSS.escape(e.id) + '"]')) && !e.closest('label'))
  .map((e) => e.id || e.name || e.type);
`;

const PROGRESS = `!!(__modal() && /^(Saving|Processing)/.test(__modal().textContent.trim()) && !/completed|error/i.test(__modal().textContent))`;

async function check(page, where, action) {
  for (const e of page.events.splice(0)) note(where, action, e);
  await until(async () => (await page.eval(PROGRESS)) !== true, 90000);
  const modal = await page.eval(`(() => { const m = __modal(); if (!m) return null; const t = m.textContent.replace(/\\s+/g, ' ').trim().slice(0, 200);
    const b = [...m.querySelectorAll('input[type=button], button')].filter((b) => b.offsetParent);
    const no = b.find((x) => /^(cancel|no|close)$/i.test((x.value || x.textContent).trim())) || b.find((x) => /^ok$/i.test((x.value || x.textContent).trim()));
    if (no) no.click(); return t; })()`);
  if (modal && !/are you sure|do you want|delete the|warning|completed successfully/i.test(modal)) note(where, action, 'message box: ' + modal);
  else logMark = logSize();
  return modal;
}

// What the last click led to: a new window, more menu entries, or nothing once the page is idle again.
async function outcome(page, known, menus) {
  let quiet = 0;
  return (await until(async () => {
    const window = (await targets()).find((x) => !known.has(x.id));
    if (window) return { window };
    if (((await page.eval(`__all('[role=menuitem]').length`)) || 0) > menus) return { menu: true };
    quiet = (await busy(page)) ? 0 : quiet + 1;
    return quiet >= 8 ? { nothing: true } : null;
  }, 60000)) || { nothing: true };
}

// A window, attached and loaded, with the helpers installed.
async function loaded(target) {
  const page = await attach(target);
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: HELPERS });
  await until(async () => (await page.eval(`location.href !== 'about:blank' && document.readyState === 'complete'`)) === true, 45000);
  await page.send('Runtime.evaluate', { expression: HELPERS });
  await settle(page);
  return page;
}

async function dialog(target, where, action, depth) {
  const page = await loaded(target);
  try {
    const info = await page.eval(`({ url: location.href, title: document.title, fields: __all('input, select, textarea, table').length, text: document.body.innerText.trim().length })`);
    if (!info || info.url === 'about:blank') return note(where, action, 'window stays empty');
    const name = info.url.replace(base, '').replace('/ecp/', '').split('?')[0];
    const at = `${where} > ${name}`;
    for (const e of page.events.splice(0)) note(at, 'open', e);
    if (/error\.aspx|errorfe\.aspx/i.test(info.url) || /^(Sorry|403|404)/.test(info.title)) return note(at, 'open', 'error page: ' + info.title);
    if (info.text < 5) return note(at, 'open', 'empty window');
    await check(page, at, 'open');
    for (const list of (await page.eval('__misaligned()')) || []) note(at, 'columns', list);
    if (visited.includes(name)) return;
    visited.push(name);
    const sections = (await page.eval(`__all('[role=tab], [class*=NavBar] a, [id*=SectionLink], [class*=navMenu] a').length`)) || 0;
    for (let i = 0; i < Math.max(sections, 1); i++) {
      let section = 'open';
      if (sections) {
        section = 'section ' + (await page.eval(`(() => { const s = __all('[role=tab], [class*=NavBar] a, [id*=SectionLink], [class*=navMenu] a')[${i}]; if (!s) return '?'; __click(s); return __label(s); })()`));
        await settle(page);
        await check(page, at, section);
      }
      for (const field of (await page.eval('__unlabelled()')) || []) note(at, section, 'unlabelled field ' + field.replace(/^ctl00_/, '').slice(-60));
      const lists = await page.eval(`__all('[class*=ListView]').length && !__rows().length`);
      if (lists) visited.push(`${name} ${section}: empty list`);
      if (depth > 0) await buttons(page, at, `__all('[class*=ToolBar] a, button, input[type=button], [class*=ToolBar] [role=button]').filter((b) => /add|browse|select|edit|\\.\\.\\./i.test(__label(b) + (b.value || '')) && !/help/i.test(__label(b)))`, depth - 1, section + ': ');
    }
  } finally {
    page.ws.close();
    await closeTarget(target.id);
  }
}

// Clicks every element `list` yields (and every entry of a menu it drops down); looks at what comes of it.
async function buttons(page, where, list, depth, prefix = '') {
  const labels = (await page.eval(`(${list}).map(__label)`)) || [];
  for (let i = 0; i < labels.length; i++) {
    if (Date.now() > deadline) return note(where, prefix + labels[i], 'not reached: the part ran out of time');
    const action = prefix + labels[i];
    const known = new Set((await targets()).map((t) => t.id));
    const menuitems = `__all('[role=menuitem]').map(__label)`;
    const before = (await page.eval(menuitems)) || [];
    const clicked = await page.eval(`(() => { const e = (${list})[${i}]; if (!e || __label(e) !== ${JSON.stringify(labels[i])}) return false; __click(e); return true; })()`);
    if (!clicked) continue;
    const got = await outcome(page, known, before.length);
    if (got.menu) {
      // the entries the click dropped down (wherever they are in the document)
      const names = ((await page.eval(menuitems)) || []).filter((n) => n && !before.includes(n));
      for (const name of names) {
        const open = new Set((await targets()).map((t) => t.id));
        const item = `__all('[role=menuitem]').find((e) => __label(e) === ${JSON.stringify(name)})`;
        const ok = await page.eval(`(() => { if (!(${item})) __click((${list})[${i}]); const e = ${item}; if (!e) return false; __click(e); return true; })()`);
        if (!ok) continue;
        const t = await outcome(page, open, 1000);
        if (t.window) await dialog(t.window, where, `${action} > ${name}`, depth);
        await check(page, where, `${action} > ${name}`);
      }
      continue;
    }
    if (got.window) await dialog(got.window, where, action, depth);
    await check(page, where, action);
  }
}

async function slab(main, path) {
  const where = path.split('?')[0].replace('/ecp/', '');
  main.events.length = 0;
  await navigate(main, path);
  if (!(await settle(main))) note(where, 'load', 'still loading after 45 s');
  await check(main, where, 'load');
  const info = await main.eval(`({ title: document.title, url: location.pathname, text: document.body.innerText.trim().length, controls: __all('a, input, select').length })`);
  if (!info) return note(where, 'load', 'no document');
  if (/error/i.test(info.url)) return note(where, 'load', 'error page');
  if (info.text < 5 && info.controls === 0) return note(where, 'load', 'empty pane');
  for (const field of (await main.eval('__unlabelled()')) || []) note(where, 'load', 'unlabelled field ' + field.slice(-60));
  const rows = (await main.eval('__rows().length')) || 0;
  for (const list of (await main.eval('__misaligned()')) || []) note(where, 'columns', list);
  if (rows) {
    await main.eval('__click(__rows()[0].querySelector("td") || __rows()[0])');
    if (!(await settle(main))) note(where, 'select row', 'details pane still loading after 45 s');
    await check(main, where, 'select row');
  }
  visited.push(`${where}: ${rows} rows`);
  await buttons(main, where, '__toolbar()', 1);
  await buttons(main, where, '__panelinks()', 1, 'link ');
}

// Loads `path` in the window: the old document is gone and the new one complete.
async function navigate(page, path) {
  await page.eval(`window.__left = true`);
  await page.send('Page.navigate', { url: base + path });
  await until(async () => (await page.eval(`!window.__left && document.readyState === 'complete'`)) === true, 45000);
}

// The groups page of a user's options: "join a group" opens the window of all groups; joining and leaving change the
// membership, and a closed group refuses.
async function join(main) {
  const where = 'MyGroups/PersonalGroups.aspx';
  const has = (group) => { const list = cmdlet('Get-DistributionGroupMember', group); if (list === null) throw new Error('no member list of ' + group); console.log(`[${part}] members of ${group}: ${list.trim().replace(/\s+/g, ' ')}`); return /^bob\b/im.test(list); };
  const button = (re) => `__toolbar().find((a) => ${re}.test(__label(a)))`;
  await open(main, '/ecp/MyGroups/PersonalGroups.aspx?rfr=owa');
  const dlg = await openFrom(main, button('/join/i'));
  if (!dlg || !dlg.eval) return note(where, 'Join a group', 'no window');
  const at = `${where} > SearchAllGroups.slab`;
  for (const [group, joins] of [['closed club', false], ['open club', true]]) {
    if (!(await selectRow(dlg, at, group))) continue;
    if (!(await until(() => dlg.eval(`(() => { const b = ${button('/^join$/i')}; if (!b) return false; __click(b); return true; })()`)))) { note(at, 'Join ' + group, 'no Join button'); continue; }
    await settle(dlg);
    let said = '';
    for (let i = 0; i < 3 && (await dlg.eval('!!__modal()')) === true; i++) {
      said += (await dlg.eval(`(() => { const m = __modal(); const t = m.textContent.replace(/\\s+/g, ' ').trim().slice(0, 200);
        const b = [...m.querySelectorAll('input[type=button], button')].filter((b) => b.offsetParent).find((b) => /^(yes|ok|close)$/i.test((b.value || b.textContent).trim()));
        if (b) b.click(); return t; })()`)) + ' ';
      await settle(dlg);
    }
    console.log(`[${part}] join ${group}: ${said}`);
    for (const e of dlg.events.splice(0)) if (joins) note(at, 'Join ' + group, e);
    if (has(group) !== joins) note(at, 'Join ' + group, joins ? 'bob is not a member' : 'bob became a member of a closed group');
    if (joins ? /error/i.test(said) : !/closed to new membership/i.test(said)) note(at, 'Join ' + group, 'message: ' + said);
    logMark = logSize();
  }
  await close(dlg);
  await open(main, '/ecp/MyGroups/PersonalGroups.aspx?rfr=owa');
  if (!(await selectRow(main, where, 'open club'))) return;
  if (!(await until(() => main.eval(`(() => { const b = ${button('/leave|depart|remove/i')}; if (!b) return false; __click(b); return true; })()`)))) return note(where, 'Leave', 'no button');
  await settle(main);
  if ((await main.eval(QUESTION)) !== true) note(where, 'Leave', 'no question');
  console.log(`[${part}] leave: ${await confirm(main)}`);
  await settle(main);
  await check(main, where, 'Leave');
  if (has('open club')) note(where, 'Leave', 'bob is still a member');
}

async function start() {
  fs.rmSync(prof, { recursive: true, force: true });
  chrome = spawn('/usr/bin/chromium', ['--headless', '--no-sandbox', '--ignore-certificate-errors', '--disable-popup-blocking',
    '--remote-debugging-port=0', `--host-resolver-rules=MAP mail.example.com:443 ${server}`, `--user-data-dir=${prof}`, '--window-size=1400,900', 'about:blank'], { stdio: 'ignore' });
  port = await until(() => { try { return Number(fs.readFileSync(`${prof}/DevToolsActivePort`, 'utf8').split('\n')[0]); } catch { return 0; } }, 60000);
  if (!port) throw new Error('chromium did not start');
  const target = await until(async () => { try { return (await targets())[0]; } catch { return null; } });
  const page = await attach(target);
  for (const c of JSON.parse(process.env.ECP_COOKIES)) await page.send('Network.setCookie', { name: c.name, value: c.value, url: base + '/' });
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: HELPERS });
  return page;
}

// The pages of the navigation: the `NavTree` the main window carries (every tab and sub-tab), and the slabs it links.
async function navigation(page) {
  const found = new Set();
  for (const path of ['/ecp/', '/ecp/?ftr=Options']) {
    await navigate(page, path);
    await settle(page);
    for (const e of page.events.splice(0)) note('navigation ' + path, 'load', e);
    const html = (await page.eval(`(() => { const docs = [document]; for (let i = 0; i < docs.length; i++) for (const f of docs[i].querySelectorAll('iframe')) { try { if (f.contentDocument) docs.push(f.contentDocument); } catch (e) {} }
      return docs.map((d) => d.documentElement.outerHTML).join(' '); })()`)) || '';
    for (const m of html.matchAll(/(?:"Url":"|(?:href|src)=")((?:\\?\/)ecp(?:\\?\/)[^"#]*?\.(?:slab|aspx)[^"#]*)"/gi)) {
      const url = m[1].replace(/\\\//g, '/').replace(/&amp;/g, '&').replace(/\\u0026/g, '&');
      if (!/default\.aspx|logoff|closewindow|error|help/i.test(url)) found.add(url);
    }
  }
  return [...found];
}

// ---- common to `flows` and `crud` -------------------------------------------------------------------------------

// The exmail cmdlet line: the output, or null. A call that hangs is reported and repeated.
function cmdlet(...args) {
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      return execFileSync(exmail, ['-c', config, ...args], { input: '', encoding: 'utf8', timeout: 60000, stdio: ['pipe', 'pipe', 'pipe'] });
    } catch (e) {
      if (e.code !== 'ETIMEDOUT') return null;
      note('cmdlet', args.slice(0, 3).join(' '), 'no answer within 60 s');
    }
  }
  return null;
}

// Every stored setting of the organization and its recipients (no mail, no logs): what a save without a change must not touch.
function settings() {
  const data = /data_dir\s*=\s*"([^"]+)"/.exec(fs.readFileSync(config, 'utf8'))[1];
  const db = new DatabaseSync(`${data}/store.db`, { readOnly: true });
  try {
    const tables = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND (name LIKE 'account%' OR name LIKE 'dir_%' OR name LIKE '%_perm' OR name = 'archive_link')").all().map((t) => t.name).filter((t) => t !== 'account_usage');
    const rows = [];
    for (const t of tables) {
      for (const r of db.prepare(`SELECT * FROM "${t}"`).all()) {
        // the change counters and the admin audit log move with every write
        if (t === 'dir_meta' && /^gen$|audit/i.test(r.key)) continue;
        // written by the retention assistant when it runs
        if (t === 'account_attr' && /^retention\.mrm_last/.test(r.name)) continue;
        const { modseq, updated, ...rest } = r;
        rows.push(t + ' ' + JSON.stringify(rest, (k, v) => (typeof v === 'bigint' ? String(v) : v))
          // a connector's `WhenChanged`, inside the stored list
          .replace(/\\"changed\\":\d+/g, ''));
      }
    }
    return rows.sort();
  } finally {
    db.close();
  }
}

const difference = (a, b) => [...a.filter((x) => !b.includes(x)).map((x) => '-' + x), ...b.filter((x) => !a.includes(x)).map((x) => '+' + x)].join(' ').slice(0, 400);

async function open(main, path) {
  for (const t of await targets()) if (t.id !== main.id) await closeTarget(t.id);
  await navigate(main, path);
  await settle(main);
  for (const e of main.events.splice(0)) note(path.split('?')[0], 'load', e);
}

async function selectRow(main, where, text) {
  const find = `__rows().find((e) => e.textContent.includes(${JSON.stringify(text)}))`;
  const ok = await until(() => main.eval(`(() => { const r = ${find}; if (!r) return false; __click(r.querySelector('td') || r); return true; })()`));
  await settle(main);
  await check(main, where, 'select ' + text);
  if (!ok) note(where, 'select ' + text, 'no such row');
  return ok;
}

// Clicks the element `expression` yields (waiting for it) and returns the window it opens, attached and loaded.
async function openFrom(page, expression) {
  const known = new Set((await targets()).map((t) => t.id));
  const before = (await page.eval(`__all('[role=menuitem]').length`)) || 0;
  if (!(await until(() => page.eval(`(() => { const e = ${expression}; if (!e) return false; __click(e); return true; })()`), 30000))) return null;
  const got = await outcome(page, known, before);
  if (got.menu) return { menu: before };
  return got.window ? loaded(got.window) : null;
}

async function close(dlg) {
  dlg.ws.close();
  await closeTarget(dlg.id);
}

const QUESTION = `(() => { const m = __modal(); return !!m && /are you sure|do you want/i.test(m.textContent); })()`;

// Presses the dialog's Save/OK. True when the dialog closed by itself or reports nothing.
async function save(dlg, where) {
  const clicked = await until(() => dlg.eval(`(() => { const b = __all('[id$=btnCommit], [id$=btnSave], button, input[type=button]').find((x) => /btnCommit|btnSave/.test(x.id) || /^(save|ok)$/i.test((x.value || x.textContent).trim())); if (!b || b.disabled) return false; __click(b); return true; })()`), 15000);
  if (!clicked) { note(where, 'save', 'no Save button'); return false; }
  let end;
  for (let asked = 0; ; asked++) {
    let quiet = 0;
    end = await until(async () => {
      if (!(await targets()).some((t) => t.id === dlg.id)) return 'closed';
      if ((await dlg.eval('!!__modal() && !(' + PROGRESS + ')')) === true) return 'message';
      quiet = (await busy(dlg)) ? 0 : quiet + 1;
      return quiet >= 20 ? 'open' : null;
    }, 90000);
    if (end !== 'message' || asked > 2 || (await dlg.eval(QUESTION)) !== true) break;
    await confirm(dlg);
    await settle(dlg);
  }
  for (const e of dlg.events.splice(0)) note(where, 'save', e);
  if (end === 'closed') { logMark = logSize(); return true; }
  if (end === 'message') return /completed successfully/i.test((await check(dlg, where, 'save')) || '');
  note(where, 'save', 'the dialog stays open');
  return false;
}

const link = (text, nth = 0) => `__all('a').filter((a) => a.textContent.trim() === ${JSON.stringify(text)})[${nth}]`;
const tool = (title) => `__toolbar().find((a) => ${title}.test(__label(a)))`;

// ---- flows ------------------------------------------------------------------------------------------------------

// What a dialog shows: its filled text boxes and list counts. A dialog that lost its object shows none.
const shown = `(() => ({ url: location.pathname, dtm: document.getElementById('aspnetForm')?.getAttribute('vm-DataTransferMode'),
  values: __all('input[type=text], textarea, select, input[type=checkbox]:checked, input[type=radio]:checked').filter((e) => e.value).length + __rows().length,
  lists: __all('[id$=statusLabel]').map((e) => e.textContent) }))()`;

// Judged only once the dialog has had the chance to fill itself.
const filled = (state) => !!state && (!!state.values || state.lists.some((t) => /[1-9]\d* total/.test(t)));
async function contents(read) {
  let last = null;
  await until(async () => filled((last = await read())), 8000);
  return last;
}

// The page's own modal popups (`ModalPopupLauncherHelper`, used where `window.showModalDialog` is missing) are frames in it.
const frameDoc = `(() => { const f = __all('iframe').filter((f) => /\\.aspx/i.test(f.contentWindow?.location?.href || '') && !/ViewUser/i.test(f.contentWindow.location.href)).pop(); return f && f.contentDocument; })()`;

async function openInFrame(from, where) {
  const state = await contents(() => from.eval(`(() => { const d = ${frameDoc}; if (!d) return null;
    return { dtm: d.getElementById('aspnetForm')?.getAttribute('vm-DataTransferMode'), url: d.location.pathname,
      values: [...d.querySelectorAll('input[type=text], textarea, select, input[type=checkbox]:checked, input[type=radio]:checked')].filter((e) => e.value).length
        + [...d.querySelectorAll('[class*=ListView] tbody tr')].filter((r) => r.textContent.trim() && !r.querySelector('th')).length,
      lists: [...d.querySelectorAll('[id$=statusLabel]')].map((e) => e.textContent) }; })()`));
  if (!state) return note(where, 'open', 'no window');
  console.log(`[flows] ${where}: ${JSON.stringify(state)}`);
  if (!filled(state)) note(`${where} ${state.url.split('/').pop()}`, 'open', 'the dialog shows no value');
  await from.eval(`(() => { const d = ${frameDoc}; const b = d && [...d.querySelectorAll('[id$=btnCommit], button, input[type=button]')].find((x) => /btnCommit/.test(x.id) || /^(save|ok)$/i.test((x.value || x.textContent).trim())); if (b) b.click(); })()`);
  await settle(from);
  await check(from, where, 'save');
}

async function openAndSave(from, expression, where) {
  const before = settings();
  const dlg = await openFrom(from, expression);
  if (!dlg || !dlg.ws) {
    await openInFrame(from, where);
  } else {
    try {
      for (const e of dlg.events.splice(0)) note(where, 'open', e);
      await check(dlg, where, 'open');
      const state = await contents(() => dlg.eval(shown));
      console.log(`[flows] ${where}: ${JSON.stringify(state)}`);
      if (!filled(state)) note(`${where} ${state?.url?.split('/').pop()}`, 'open', 'the dialog shows no value');
      await save(dlg, where);
    } finally {
      await close(dlg);
    }
  }
  await settle(from);
  const changed = difference(before, settings());
  if (changed) note(where, 'save without a change', 'settings changed: ' + changed);
}

// The archive dialog of the details pane shows the archive's name and quotas, saves a new name and warning, and shows
// them again when reopened.
async function archive(main) {
  const where = 'Mailboxes pane In-Place Archive';
  const state = () => cmdlet('Get-Mailbox', 'bob@example.com', '--fl', 'ArchiveName,ArchiveWarningQuota') || '';
  const view = `__all('a[id$=ArchiveDetails_button]')[0]`;
  // the quota boxes are `DropDownTextBox`es: a text box laid over a list, inside the element that has the id
  const box = (end) => `((e) => !e ? '' : e.tagName === 'INPUT' ? e.value : e.querySelector('input')?.value || '')(__all('[id$=${end}]')[0])`;
  const boxes = `({ name: ${box('_archiveName')}, quota: ${box('_archiveQuota')}, warning: ${box('_archiveWarning')} })`;
  const opened = async (act) => {
    await open(main, '/ecp/UsersGroups/Mailboxes.slab?showhelp=false');
    if (!(await selectRow(main, 'Mailboxes', 'Bob'))) return null;
    const dlg = await openFrom(main, view);
    if (!dlg || !dlg.ws) return note(where, 'View details', 'no window');
    try {
      await check(dlg, where, 'open');
      let got = null;
      await until(async () => { got = await dlg.eval(boxes); return !!got && !!got.name && !!got.quota && !!got.warning; }, 20000);
      console.log(`[flows] ${where}: ${JSON.stringify(got)}`);
      if (!got || !got.name || !got.quota || !got.warning) note(where, 'open', 'the dialog is empty: ' + JSON.stringify(got));
      else await act(dlg);
      return got;
    } finally {
      await close(dlg);
    }
  };
  const first = await opened(async (dlg) => {
    await fill(dlg, 'archiveName', 'ZZ clicked archive');
    // the box shows GB (`Archive quota (GB)`)
    await dlg.eval(`(() => { const e = __all('[id$=_archiveWarning] input')[0]; e.focus(); e.value = '50'; e.dispatchEvent(new Event('change', { bubbles: true })); e.blur(); })()`);
    await save(dlg, where);
  });
  if (!first || !first.name) return;
  const said = state();
  if (!/ZZ clicked archive/.test(said) || !/50 GB/.test(said)) note(where, 'save', 'Get-Mailbox says ' + said.replace(/\s+/g, ' ').slice(0, 200));
  const again = await opened(async () => {});
  if (again && (again.name !== 'ZZ clicked archive' || again.warning !== '50')) note(where, 'reopen', 'shows ' + JSON.stringify(again));
}

async function flows(main) {
  // the list's details pane: `PropertyCommand`s with `datatransfermode` Isolation
  const mailboxes = '/ecp/UsersGroups/Mailboxes.slab?showhelp=false';
  await open(main, mailboxes);
  if (await selectRow(main, 'Mailboxes', 'Alice')) {
    await until(() => main.eval(`!!${link('View details')}`), 90000);
    const ids = (await main.eval(`__all('a').filter((a) => a.textContent.trim() === 'View details').map((a) => a.id)`)) || [];
    if (!ids.length) note('Mailboxes', 'details pane', 'no View details link');
    for (let i = 0; i < ids.length; i++) await openAndSave(main, link('View details', i), `Mailboxes pane View details ${i}`);
  }
  // Bob has an archive (Alice none): "View details" of In-Place Archive, a `PropertyCommand` in a window of its own
  await archive(main);
  // opening "View details" of the mobile devices and saving keeps the mailbox's policy
  const cas = cmdlet('Get-CASMailbox', 'alice@example.com', '--fl', 'ActiveSyncMailboxPolicy') || '';
  if (!/strict/.test(cas)) note('Mailboxes', 'save without a change', 'the mobile device mailbox policy is gone: ' + cas.slice(0, 400));
  // the public folder pane: `EditPermissionsCommand`
  await open(main, '/ecp/PublicFolders/PublicFolders.slab?showhelp=false');
  if (await selectRow(main, 'PublicFolders', 'Announcements')) {
    await openAndSave(main, link('Manage'), 'PublicFolders pane Manage permissions');
  }
  // the mailbox's properties page: `ViewDetailsButton`s with `datatransfermode` Collaboration
  await open(main, mailboxes);
  if (await selectRow(main, 'Mailboxes', 'Alice')) {
    const edit = await openFrom(main, tool('/^edit/i'));
    if (!edit || !edit.ws) return note('Mailboxes', 'Edit', 'no window');
    await edit.eval(`(() => { const s = __all('a, [role=tab]').find((e) => /mailbox features/i.test(e.textContent)); if (s) __click(s); })()`);
    await settle(edit);
    const n = (await edit.eval(`__all('a').filter((a) => a.textContent.trim() === 'View details').length`)) || 0;
    if (!n) note('EditMailbox', 'mailbox features', 'no View details link');
    for (let i = 0; i < n; i++) await openAndSave(edit, link('View details', i), `EditMailbox View details ${i}`);
    await close(edit);
  }
}

// ---- toggles ----------------------------------------------------------------------------------------------------

// Answers the question a command asks, if it asks one. Returns its text.
async function confirm(page) {
  return page.eval(`(() => { const m = __modal(); if (!m) return null; const t = m.textContent.replace(/\\s+/g, ' ').trim().slice(0, 200);
    const b = [...m.querySelectorAll('input[type=button], button')].filter((b) => b.offsetParent).find((b) => /^(yes|ok)$/i.test((b.value || b.textContent).trim()));
    if (b && !/completed|error|Saving|Processing/i.test(t)) b.click(); return t; })()`);
}

// Fills the page's modal popup (a frame) with `actions` (statements over its document `d`) and presses its OK.
async function inFrame(page, where, actions) {
  const ready = await until(() => page.eval(`(() => { const d = ${frameDoc}; return !!d && d.readyState === 'complete' && !!d.querySelector('[id$=btnCommit]'); })()`), 2000);
  if (!ready) return false;
  await settle(page);
  const done = await page.eval(`(() => { const d = ${frameDoc};
    const box = (id, on) => { const e = d.querySelector('[id$=' + id + ']'); if (!e) throw new Error('no ' + id); if (e.checked !== on) e.click(); };
    const text = (id, v) => { const e = d.querySelector('[id$=' + id + ']'); if (!e) throw new Error('no ' + id); e.focus(); e.value = v; for (const k of ['input', 'keyup', 'change', 'blur']) e.dispatchEvent(new Event(k, { bubbles: true })); };
    try { ${actions} } catch (e) { return e.message; }
    d.querySelector('[id$=btnCommit]').click(); return true; })()`);
  if (done !== true) note(where, 'dialog', String(done));
  await settle(page);
  await check(page, where, 'dialog OK');
  return true;
}

// Clicks `#...suffix`, answers its question or fills its dialog, and returns how the stored settings changed. The
// properties page is saved when that alone changed nothing.
async function command(page, suffix, where, actions = '') {
  const before = settings();
  const known = new Set((await targets()).map((t) => t.id));
  const clicked = await until(() => page.eval(`(() => { const e = __all('[id$=${suffix}]')[0]; if (!e) return false; __click(e); return true; })()`), 30000);
  if (!clicked) { note(where, suffix, 'no such link'); return null; }
  await outcome(page, known, 99);
  for (const e of page.events.splice(0)) note(where, suffix, e);
  // a warning the page raised by itself may be in front of the link's question
  let asked = false;
  for (let i = 0; i < 3 && (await page.eval('!!__modal()')) === true; i++) {
    asked = asked || (await page.eval(QUESTION)) === true;
    console.log(`[${part}] ${suffix}: ${await confirm(page)}`);
    await settle(page);
  }
  if (asked) {
    await check(page, where, suffix);
  } else {
    // (an "Enable" link may just do it)
    await inFrame(page, `${where} ${suffix}`, actions);
  }
  let changed = difference(before, settings());
  if (!changed) {
    await save(page, `${where} ${suffix}`);
    changed = difference(before, settings());
  }
  return { changed };
}

// The Enable/Disable links of the "mailbox features" section of a mailbox's properties: each changes the store and its
// counterpart changes it back.
const PAIRS = [['disableEAS_button', 'enableEAS_button'], ['disableMOWA_button', 'enableMOWA_button'], ['disableOWA_button', 'enableOWA_button'],
  ['disableImap_button', 'enableImap_button'], ['disablePop_button', 'enablePop_button'], ['disableMapi_button', 'enableMapi_button'],
  ['enableLitigation_button', 'disableLitigation_button'], ['enableArchivePopup_button', 'disableArchiveSwitch_button']];

async function features(main) {
  await open(main, '/ecp/UsersGroups/Mailboxes.slab?showhelp=false');
  if (!(await selectRow(main, 'Mailboxes', 'Alice'))) return null;
  const edit = await openFrom(main, tool('/^edit/i'));
  if (!edit || !edit.ws) { note('Mailboxes', 'Edit', 'no window'); return null; }
  await edit.eval(`(() => { const s = __all('a, [role=tab]').find((e) => /mailbox features/i.test(e.textContent)); if (s) __click(s); })()`);
  await settle(edit);
  return edit;
}

// The dialogs of the same section: what is typed, and what the cmdlet must then say.
const DIALOGS = [
  ['MailboxMsgSizeRestriction_button', "box('chkSendMaxLimits', true); text('tbxSendMaxLimits', '1234'); box('chkReceiveMaxLimits', true); text('tbxReceiveMaxLimits', '2345');", 'MaxSendSize,MaxReceiveSize', [/MaxSendSize\s*:\s*1\.205 MB/, /MaxReceiveSize\s*:\s*2\.29 MB/]],
  ['MailboxMsgSizeRestriction_button', "box('chkSendMaxLimits', false); box('chkReceiveMaxLimits', false);", 'MaxSendSize,MaxReceiveSize', [/MaxSendSize\s*:\s*Unlimited/i, /MaxReceiveSize\s*:\s*Unlimited/i]],
  ['DeliveryOptionsDetail_button', "text('tbxRecipientLimits', '55');", 'RecipientLimits', [/RecipientLimits\s*:\s*55/]],
  ['DeliveryOptionsDetail_button', "box('chkEnabledForwarding', false);", 'ForwardingAddress', [/ForwardingAddress\s*:\s*$/m]],
  ['MessageDeliveryRestrictionDetail_button', "box('chkRequireSenderAuthentication', true);", 'RequireSenderAuthenticationEnabled', [/:\s*True/]],
  ['MessageDeliveryRestrictionDetail_button', "box('chkRequireSenderAuthentication', false);", 'RequireSenderAuthenticationEnabled', [/:\s*False/]],
];

async function toggles(main) {
  const inTime = (what) => Date.now() < deadline || note('EditMailbox', what, 'not reached: the part ran out of time');
  const state = (props) => cmdlet('Get-Mailbox', 'alice@example.com', '--fl', props) || '';
  for (const [button, actions, props, wanted] of shard === 0 ? DIALOGS.filter(([b]) => new RegExp(process.env.ECP_ONLY || '.', 'i').test(b)) : []) {
    if (!inTime(button)) continue;
    const edit = await features(main);
    if (!edit) return;
    const done = await command(edit, button, 'EditMailbox mailbox features', actions);
    await close(edit);
    const got = state(props);
    if (done && !wanted.every((r) => r.test(got))) note('EditMailbox mailbox features', `${button} ${actions}`, `Get-Mailbox says ${got.replace(/\s+/g, ' ').slice(0, 200)}`);
    else console.log(`[toggles] ${button}: ${got.replace(/\s+/g, ' ').trim()}`);
  }
  // each link, then its counterpart
  const only = new RegExp(process.env.ECP_ONLY || '.', 'i');
  for (const [first, second] of shard === 1 ? PAIRS.filter(([first]) => only.test(first)) : []) {
    if (!inTime(first)) continue;
    for (const link of [first, second]) {
      const edit = await features(main);
      if (!edit) return;
      const done = await command(edit, link, 'EditMailbox mailbox features');
      await close(edit);
      if (!done) break;
      if (!done.changed) { note('EditMailbox mailbox features', link, 'nothing changed'); break; }
      console.log(`[toggles] ${link}: ${done.changed.slice(0, 160)}`);
    }
  }
}

// ---- create, edit, delete ---------------------------------------------------------------------------------------

// Sets the field whose id ends in `id` (a text box; `true` clicks a radio button or check box).
async function fill(dlg, id, value) {
  return dlg.eval(`(() => {
    const e = __all('[id$=' + ${JSON.stringify(id)} + ']')[0];
    if (!e) return false;
    if (${JSON.stringify(value)} === true) { e.click(); return true; }
    e.focus(); e.value = ${JSON.stringify(value)};
    for (const k of ['input', 'keyup', 'change', 'blur']) e.dispatchEvent(new Event(k, { bubbles: true }));
    return true; })()`);
}

// One kind: the page, the New entry, what to type, and the cmdlet that must (not) find the object.
// One kind: the page, the New entry, what to type, and the cmdlet that must (not) find the object.
const PASSWORD = 'Zz9!' + Math.random().toString(36).slice(2, 12) + 'Aa';
const mail = (n) => `${n}@elsewhere.example`;
const NAMED = (name) => [['tbxDisplayName', name], ['tbxAlias', name.toLowerCase().replace(/ /g, '')]];
// Presses the dialog's button `#...suffix` and waits.
async function press(dlg, expression, where) {
  if (!(await until(() => dlg.eval(`(() => { const e = ${expression}; if (!e) return false; __click(e); return true; })()`), 15000))) note(where, 'new', 'no ' + expression);
  await settle(dlg);
}
const id = (suffix) => `__all('[id$=${suffix}]')[0]`;
// OK of a picker window: it closes itself, so nothing more is asked of it (an evaluation in a closed window never ends).
async function pressOk(picker, where) {
  picker.eval(`setTimeout(() => __click(__all('[id$=btnCommit]')[0]), 100)`);
  if (!(await until(async () => !(await targets()).some((t) => t.id === picker.id), 15000))) note(where, 'new', 'the picker stays open');
}

// The send connector wizard: a custom connector with MX routing, one address space and one source server.
async function sendConnector(dlg, where) {
  await fill(dlg, 'tbxName', 'ZZcrud send');
  await press(dlg, id('rblSendConnectorType_0'), where);
  await press(dlg, id('btnNext'), where);
  await press(dlg, id('btnNext'), where);
  await press(dlg, `__all('a').filter((a) => __label(a) === 'Add')[0]`, where);
  await fill(dlg, 'AddressSpaceEntryPage_contentContainer_tbxAddress', 'zzcrud.example');
  await press(dlg, id('btnCommit'), where);
  await press(dlg, id('btnNext'), where);
  const picker = await openFrom(dlg, `__all('a').filter((a) => __label(a) === 'Add')[0]`);
  if (!picker || !picker.eval) return note(where, 'new', 'no server picker');
  await press(picker, `__rows()[0] && (__rows()[0].querySelector('td') || __rows()[0])`, where);
  await pressOk(picker, where);
  await settle(dlg);
}

// The new mail flow rule editor: a condition and an action of the drop-downs; the action asks for its text.
async function transportRule(dlg, where) {
  await fill(dlg, 'txtRuleName', 'ZZcrud rule');
  await press(dlg, id('btnMoreOption'), where);
  await press(dlg, `__all('[id*=ConditionEditor] .ddBoxTxtTd')[0]`, where);
  await press(dlg, `__all('.cbItm').find((e) => /apply to all messages/i.test(e.textContent))`, where);
  await press(dlg, `__all('[id*=ActionEditor] .ddBoxTxtTd')[0]`, where);
  await press(dlg, `__all('.cbItm').find((e) => /prepend the subject/i.test(e.textContent))`, where);
  await fill(dlg, 'txtBox', 'ZZ:');
  await press(dlg, id('dlgModalError_OK'), where);
}

// A device access rule: a family and a model of the pickers.
async function accessRule(dlg, where) {
  for (const [n, value] of [[0, 'SmartPhone'], [1, 'ZZPhone']]) {
    const picker = await openFrom(dlg, `__all('[id$=browseButton]')[${n}]`);
    if (!picker || !picker.eval) return note(where, 'new', 'no picker ' + n);
    await press(picker, `__rows().filter((r) => r.textContent.includes('${value}')).map((r) => r.querySelector('td') || r)[0]`, where);
    await pressOk(picker, where);
    await settle(dlg);
  }
  await press(dlg, id('rdAccessState_0'), where);
}

const KINDS = [
  { slab: 'RulesEditor/TransportRules.slab', menu: /create a new rule/i, name: 'ZZcrud rule', make: transportRule, change: ['rulecomments', 'ZZ commented', 'Comments'], get: 'Get-TransportRule' },
  { slab: 'PhoneVoice/ActiveSyncAccess.aspx', name: 'ZZPhone (DeviceModel)', make: accessRule, change: ['rdAccessState_1', true, 'AccessLevel', 'Block'], get: 'Get-ActiveSyncDeviceAccessRule' },
  { slab: 'UsersGroups/AdminRoleGroups.slab', name: 'ZZcrud rolegroup', fields: [['tbxDisplayName', 'ZZcrud rolegroup']], change: ['tbxDescription', 'ZZ described', 'Description'], get: 'Get-RoleGroup' },
  { slab: 'Organize/OrganizationRetentionPolicyTags.slab', menu: /personal/i, name: 'ZZcrud tag', fields: [['tbxRetentionTagName', 'ZZcrud tag'], ['txtAgeLimit', '90']], change: ['tbxComment', 'ZZ commented', 'Comment'], get: 'Get-RetentionPolicyTag' },
  { slab: 'Organize/RetentionPolicies.slab', name: 'ZZcrud policy', fields: [['tbxRetentionPolicyName', 'ZZcrud policy']], nameField: 'tbxRetentionPolicyName', nameProperty: 'Name', get: 'Get-RetentionPolicy' },
  { slab: 'ConnectorMgmt/SendConnectors.aspx', name: 'ZZcrud send', make: sendConnector, change: ['tbxComment', 'ZZ commented', 'Comment'], get: 'Get-SendConnector' },
  { slab: 'UsersGroups/DistributionGroups.aspx', menu: /^distribution group/i, name: 'ZZcrud dist', fields: NAMED('ZZcrud dist'), get: 'Get-DistributionGroup' },
  { slab: 'UsersGroups/DistributionGroups.aspx', menu: /^security group/i, name: 'ZZcrud sec', fields: NAMED('ZZcrud sec'), get: 'Get-DistributionGroup' },
  { slab: 'UsersGroups/Contacts.slab', menu: /^mail contact/i, name: 'ZZcrud contact', fields: [...NAMED('ZZcrud contact'), ['lgvName_tbxName', 'ZZcrud contact'], ['tbxExternalEmail', mail('zzcontact')]], get: 'Get-MailContact' },
  { slab: 'UsersGroups/Contacts.slab', menu: /^mail user/i, name: 'ZZcrud mailuser', fields: [['tbxAlias', 'zzcrudmailuser'], ['tbxExternalEmailAddress', mail('zzmailuser')], ['rblMailUserTypeSelectNew', true], ['tbxDisplayName', 'ZZcrud mailuser'], ['contentContainer_tbxName', 'ZZcrud mailuser'], ['tbxUserPrincipalName', 'zzcrudmailuser'], ['tbxPassword', PASSWORD], ['tbxConfirmPassword', PASSWORD]], get: 'Get-MailUser' },
  { slab: 'UsersGroups/ResourceMailboxes.slab', menu: /^room mailbox/i, name: 'ZZcrud room', fields: [['tbxRoomName', 'ZZcrud room'], ['tbxAlias', 'zzcrudroom']], get: 'Get-Mailbox' },
  { slab: 'UsersGroups/ResourceMailboxes.slab', menu: /^equipment mailbox/i, name: 'ZZcrud equip', fields: [['tbxRoomName', 'ZZcrud equip'], ['tbxAlias', 'zzcrudequip']], get: 'Get-Mailbox' },
  { slab: 'UsersGroups/SharedMailboxes.slab', name: 'ZZcrud shared', fields: NAMED('ZZcrud shared'), get: 'Get-Mailbox' },
];

async function crudOne(main, k) {
  const path = `/ecp/${k.slab}?showhelp=false`;
  const where = `${k.slab.split('/')[1]} ${k.name}`;
  const exists = (name) => cmdlet(k.get, name) !== null;
  await open(main, path);
  // create
  let dlg = await openFrom(main, tool('/^new/i'));
  if (dlg && dlg.menu !== undefined) dlg = await openFrom(main, `__all('[role=menuitem]').find((e) => ${k.menu}.test(__label(e)))`);
  if (!dlg || dlg.menu !== undefined) return note(where, 'new', 'no dialog');
  if (k.make) await k.make(dlg, where);
  for (const [id, value] of k.fields || []) if (!(await fill(dlg, id, value))) note(where, 'new', 'no field ' + id);
  const saved = await save(dlg, where + ' new');
  await close(dlg);
  if (!exists(k.name)) {
    console.log(`[crud] ${k.get} lists: ${cmdlet(k.get)}`);
    return note(where, 'new', `${k.get} does not find it${saved ? ' although the dialog closed' : ''}`);
  }
  // edit: the display name
  await open(main, path);
  // (a kind with `change` edits that property instead of the name)
  const renamed = k.change ? k.name : k.name + ' 2';
  if (await selectRow(main, where, k.name)) {
    dlg = await openFrom(main, tool('/^edit/i'));
    if (!dlg) note(where, 'edit', 'no dialog');
    else {
      if (k.change) {
        // [field, what to type (true: click it), the property, what the cmdlet then shows]
        const [id, value, property, wanted = value] = k.change;
        if (!(await fill(dlg, id, value))) note(where, 'edit', 'no field ' + id);
        await save(dlg, where + ' edit');
        await close(dlg);
        const has = () => (cmdlet(k.get, k.name, '--fl', property) || '').includes(wanted);
        if (!has()) note(where, 'edit', `${k.get} does not show the new ${property}: ${cmdlet(k.get, k.name, '--fl', property)}`);
        // reload: the dialog shows what was stored, and a save without a change keeps everything
        await open(main, path);
        const before = settings();
        if (await selectRow(main, where, k.name)) {
          dlg = await openFrom(main, tool('/^edit/i'));
          if (!dlg) note(where, 'edit again', 'no dialog');
          else {
            const shown = await until(() => dlg.eval(`(() => { const e = __all('[id$=${id}]')[0]; return !!e && (${value === true} ? e.checked : e.value === ${JSON.stringify(value)}); })()`), 15000);
            if (!shown) note(where, 'edit again', 'the dialog does not show the stored value');
            await save(dlg, where + ' edit again');
            await close(dlg);
            const changed = difference(before, settings());
            if (changed) note(where, 'edit again', 'a save without a change changed: ' + changed);
            if (!has()) note(where, 'edit again', `${property} is lost`);
          }
        }
      } else
      // (a room or equipment mailbox's display name is `tbxName`)
      if (!(await fill(dlg, 'tbxDisplayName', renamed)) && !(await fill(dlg, 'tbxName', renamed)) && !(k.nameField && (await fill(dlg, k.nameField, renamed)))) note(where, 'edit', 'no display name field');
      if (!k.change) {
      await save(dlg, where + ' edit');
      await close(dlg);
      const by = k.nameProperty || 'DisplayName';
      const got = cmdlet(k.get, k.name, '--fl', by) || cmdlet(k.get, renamed, '--fl', by) || '';
      if (!got.includes(renamed)) note(where, 'edit', `${k.get} does not show the new name`);
      }
    }
  }
  // delete
  await open(main, path);
  const listed = (await main.eval(`__rows().map((r) => r.textContent).find((t) => t.includes(${JSON.stringify(k.name)})) || ''`)).includes(renamed) ? renamed : k.name;
  if (await selectRow(main, where, listed)) {
    await main.eval(`__click(${tool('/^(delete|remove)/i')})`);
    if (!(await until(() => main.eval('!!__modal()'), 30000))) note(where, 'delete', 'no confirmation');
    await main.eval(`(() => { const m = __modal(); const b = m && [...m.querySelectorAll('input[type=button], button')].find((b) => /^(yes|ok)$/i.test((b.value || b.textContent).trim())); if (b) b.click(); })()`);
    await settle(main);
    await check(main, where, 'delete');
    if (exists(k.name) || exists(listed)) note(where, 'delete', `${k.get} still finds it`);
  }
}

// ---- the edit dialogs -------------------------------------------------------------------------------------------

// The tabs of a dialog, as `dialog` finds them.
const TABS = `__all('[role=tab], [class*=NavBar] a, [id*=SectionLink], [class*=navMenu] a')`;

// What the visible part of a property page shows against the object its view model loaded (`GetObject`'s answer, on demand
// merged into it): every field bound to a property the object has must show something, and a tab of a `ReadOnDemand` page
// must have loaded its section's workflow. (`Page.get_current().$2h_0`: the view models; `$6N_3`: the workflows loaded.)
const STATE = String.raw`(() => {
  const vms = window.Page && Page.get_current() ? Page.get_current().$2h_0.filter((v) => v.get_Results) : [];
  const vm = vms[0];
  const result = vm && vm.get_Results();
  const row = result && result.Output && result.Output[0];
  const seen = (e) => !!(e.offsetParent || e.getClientRects().length);
  const sections = [...document.querySelectorAll('[data-control=Section]')].filter(seen);
  const scopes = sections.length ? sections : [document.body];
  const missing = [];
  let bound = 0, filled = 0;
  const shows = (e, checked) => {
    const boxes = e.matches('input, select, textarea') ? [e] : [...e.querySelectorAll('input:not([type=hidden]), select, textarea')];
    const ticks = boxes.filter((b) => b.type === 'checkbox' || b.type === 'radio');
    if (checked) return ticks.some((b) => b.checked);
    if (ticks.length && ticks.length === boxes.length) return ticks.some((b) => b.checked);
    if (boxes.some((b) => b.type !== 'checkbox' && b.type !== 'radio' && b.type !== 'button' && b.value)) return true;
    return [...e.querySelectorAll('tbody tr, li')].some((r) => r.textContent.trim()) || (!boxes.length && !!e.textContent.trim());
  };
  for (const scope of scopes) for (const e of scope.querySelectorAll('[data-text], [data-value], [data-checked]')) {
    if (!seen(e)) continue;
    for (const kind of ['data-text', 'data-value', 'data-checked']) {
      const text = e.getAttribute(kind);
      const m = text && /^\{\s*([A-Za-z_]\w*)\s*[,}]/.exec(text);
      if (!m || /ConvertTo|OneWayToSource/.test(text) || !row) continue;
      const v = row[m[1]];
      if (v === null || v === undefined || v === '' || v === false || (Array.isArray(v) && !v.length)) continue;
      bound++;
      if (shows(e, kind === 'data-checked' && v === true)) filled++;
      else missing.push(m[1] + ' (' + (e.id || e.tagName).split('_').pop() + ')');
    }
  }
  const lazy = vm && vm.get_ReadOnDemand && vm.get_ReadOnDemand();
  return { vms: vms.length, answer: !!row, errors: (result && result.ErrorRecords || []).map((r) => r.Message).join(' ').slice(0, 160),
    bindings: [...document.querySelectorAll('[data-text], [data-value], [data-checked]')].filter((e) => !/\{(IsReadOnly|DefaultCaptionText)\b/.test([e.dataset.text, e.dataset.value, e.dataset.checked].join())).length, bound, filled, missing,
    values: __all('input[type=text], textarea, select, input[type=checkbox]:checked, input[type=radio]:checked').filter((e) => e.value).length + __rows().length,
    unloaded: lazy ? sections.map((s) => s.getAttribute('Workflow')).filter((w) => w && !(w in vm.$6N_3)) : [] };
})()`;

async function editDialog(dlg, where) {
  const url = await dlg.eval('location.pathname');
  const at = `${where} > ${(url || '?').replace('/ecp/', '')}`;
  await check(dlg, at, 'open');
  const tabs = (await dlg.eval(`${TABS}.length`)) || 0;
  let bound = 0, answered = false, bindings = 0, values = 0, vms = 0;
  for (let i = 0; i < Math.max(tabs, 1); i++) {
    let tab = 'open';
    if (tabs) {
      tab = 'tab ' + (await dlg.eval(`(() => { const t = ${TABS}[${i}]; if (!t) return '?'; __click(t); return __label(t); })()`));
      await settle(dlg);
      await check(dlg, at, tab);
    }
    let state = null;
    await until(async () => { state = await dlg.eval(STATE); return !!state && !state.missing.length && !state.unloaded.length && (state.vms > 0 || (!state.bindings && state.values > 0)); }, 8000);
    if (!state) { note(at, tab, 'no document'); continue; }
    bound += state.bound;
    answered ||= state.answer;
    values = Math.max(values, state.values);
    vms = Math.max(vms, state.vms);
    bindings = Math.max(bindings, state.bindings);
    if (state.vms > 1) note(at, tab, `${state.vms} view models on one page`);
    if (state.errors) note(at, tab, 'error records: ' + state.errors);
    if (state.missing.length) note(at, tab, 'empty though the object has it: ' + state.missing.join(', '));
    if (state.unloaded.length) note(at, tab, 'workflow not loaded: ' + state.unloaded.join(', '));
    for (const e of dlg.events.splice(0)) note(at, tab, e);
  }
  // a form the server renders (no view model, nothing bound to a property) is judged by what it shows
  if (!bindings && !vms) { if (!values) note(at, 'open', 'the dialog shows no value'); }
  else if (!answered) note(at, 'open', 'the dialog loaded no object');
  else if (!bound) note(at, 'open', 'no bound field has a value');
  console.log(`[edit] ${at}: ${tabs} tabs, ${bound} values compared${vms ? '' : `, rendered by the server: ${values} values shown`}`);
}

// The data rows of the lists (not the toolbar, menu and column header entries `__rows` also sees).
// (a header row is all capitals)
const DATA = `__rows().filter((r) => { const t = r.textContent.trim(); return r.tagName === 'TR' && t !== t.toUpperCase() && !/[▼▲]|^(New|More|Select (server|type))/.test(t); })`;

// Every row of every list, opened as the list does it: the row selected, then Edit.
async function edits(main) {
  const only = new RegExp(process.env.ECP_ONLY || '.', 'i');
  const slabs = (await navigation(main)).filter((s) => only.test(s)).sort().filter((_, i) => i % shards === shard);
  for (const path of slabs) {
    const where = path.split('?')[0].replace('/ecp/', '');
    for (let row = 0, rows = 1; row < Math.min(rows, 8); row++) {
      if (Date.now() > deadline) return note(where, 'load', 'not reached: the part ran out of time');
      await open(main, path);
      rows = (await main.eval(`${DATA}.length`)) || 0;
      if (!rows) break;
      const name = await main.eval(`(() => { const r = ${DATA}[${row}]; if (!r) return null; __click(r.querySelector('td') || r); return r.textContent.replace(/\\s+/g, ' ').trim().slice(0, 40); })()`);
      if (name === null) continue;
      await settle(main);
      await check(main, where, 'select ' + name);
      if ((await main.eval(`!!(${tool('/^edit/i')})`)) !== true) continue;
      const dlg = await openFrom(main, tool('/^edit/i'));
      if (!dlg || !dlg.ws) {
        // a dialog in the page itself (`ModalPopupLauncherHelper`), or an editor the list shows in place
        if (!(await main.eval(`!!(${frameDoc}) || !!__modal()`))) console.log(`[edit] ${where} ${name}: Edit opened no window`);
        else await check(main, where, 'edit ' + name);
        continue;
      }
      try {
        await editDialog(dlg, `${where} [${name}]`);
      } finally {
        await close(dlg);
      }
    }
    fs.writeFileSync(`${out}/${part}.json`, JSON.stringify({ findings, visited }, null, 1));
  }
}

// ---- mobile -----------------------------------------------------------------------------------------------------

// Through the navigation, as a user gets there: the "mobile" tab, "mobile device access", a new device access rule made
// with the two pickers, and a quarantined device allowed.
async function mobile(main) {
  const where = 'mobile device access';
  await open(main, '/ecp/');
  const link = (text) => `__all('a, [role=tab]').find((e) => e.textContent.trim().toLowerCase() === ${JSON.stringify(text)})`;
  for (const tab of ['mobile', 'mobile device access']) {
    if (!(await until(() => main.eval(`(() => { const e = ${link(tab)}; if (!e) return false; __click(e); return true; })()`), 30000))) return note(where, 'navigation', 'no tab ' + tab);
    await settle(main);
  }
  if (!(await until(() => main.eval(`__rows().some((r) => /bob/i.test(r.textContent))`), 30000))) note(where, 'load', 'the quarantined device is not listed');
  await check(main, where, 'load');

  // a new rule: the family with its picker, then "only this model" with the model picker
  const button = (title) => `__toolbar().find((a) => ${title}.test(__label(a)))`;
  const rules = async () => cmdlet('Get-ActiveSyncDeviceAccessRule') || '';
  const newRule = async () => {
    const news = `__toolbar().filter((a) => /^new/i.test(__label(a)))`;
    const known = new Set((await targets()).map((t) => t.id));
    if (!(await until(() => main.eval(`(() => { const e = ${news}.pop(); if (!e) return false; __click(e); return true; })()`), 30000))) return null;
    const got = await outcome(main, known, 0);
    return got.window ? loaded(got.window) : null;
  };
  // the family with its picker, then the model with its picker ("all models" first, then one model)
  const pick = async (dlg, picker, choose) => {
    const known = new Set((await targets()).map((t) => t.id));
    if (!(await until(() => dlg.eval(`(() => { const e = __all('button[id*=${picker}_]')[0]; if (!e || e.disabled) return false; __click(e); return true; })()`), 30000))) return note(where, 'new rule', 'no browse button of ' + picker);
    const got = await outcome(dlg, known, 99);
    if (!got.window) return note(where, 'new rule', 'the picker does not open: ' + picker);
    const list = await loaded(got.window);
    if (!(await until(() => list.eval('__rows().length'), 30000))) note(where, 'picker ' + picker, 'empty list');
    console.log(`[mobile] ${picker}: ${await list.eval(`__rows().map((r) => r.textContent.replace(/\\s+/g, ' ').trim()).join(' | ')`)}`);
    await list.eval(`(() => { const r = ${choose}; __click(r.querySelector('input[type=radio], td') || r); })()`);
    await settle(list);
    for (const e of list.events.splice(0)) note(where, 'picker ' + picker, e);
    await list.eval(`(() => { const b = __all('button, input[type=button]').find((x) => /^(ok|save)$/i.test((x.value || x.textContent).trim())); if (b) __click(b); })()`);
    await until(async () => !(await targets()).some((t) => t.id === got.window.id), 30000);
    list.ws.close();
    await settle(dlg);
  };
  const row = (text) => `__rows().find((e) => new RegExp('${text}', 'i').test(e.textContent.trim()))`;
  for (const [kind, choose] of [['one model', row('ZZPhone')], ['every model', row('^All models')]]) {
    const before = await rules();
    const dlg = await newRule();
    if (!dlg) return note(where, 'new ' + kind, 'no dialog');
    await pick(dlg, 'pkrDeviceFamily', row('^SmartPhone'));
    await pick(dlg, 'pkrDeviceModel', choose);
    await dlg.eval(`(() => { const r = __all('input[type=radio]').find((e) => e.value === 'Block'); if (r) r.click(); })()`);
    await save(dlg, where + ' new ' + kind);
    await close(dlg);
    await settle(main);
    const after = await rules();
    if (after === before) note(where, 'new ' + kind, 'no new rule: ' + after.slice(0, 300));
    console.log(`[mobile] rules after ${kind}: ${after.replace(/\s+/g, ' ').slice(0, 500)}`);
  }

  // allow the quarantined device (the rules just made may block it: take them away again)
  for (const line of (await rules()).split('\n')) {
    const name = /^(.+?) \((DeviceType|DeviceModel)\)/.exec(line.trim());
    if (name && !/quarantine/i.test(line)) cmdlet('Remove-ActiveSyncDeviceAccessRule', name[0], '-Confirm:$false');
  }
  await open(main, '/ecp/PhoneVoice/ActiveSyncAccess.aspx?showhelp=false');
  if (!(await selectRow(main, where, 'Bob'))) return;
  const allow = await until(() => main.eval(`(() => { const e = ${button('/allow/i')}; if (!e) return false; __click(e); return true; })()`), 30000);
  if (!allow) return note(where, 'allow', 'no Allow command');
  await settle(main);
  if ((await main.eval('!!__modal()')) === true) await confirm(main);
  await settle(main);
  await check(main, where, 'allow');
  const cas = cmdlet('Get-CASMailbox', 'bob@example.com', '--fl', 'ActiveSyncAllowedDeviceIDs') || '';
  if (!/ZZCLICKbob/.test(cas)) note(where, 'allow', 'no allowed device id: ' + cas.slice(0, 200));
  console.log('[mobile] done');
}

(async () => {
  try {
    const main = await start();
    if (mode === 'crawl') {
      const only = new RegExp(process.env.ECP_ONLY || '.', 'i');
      const slabs = (await navigation(main)).filter((s) => only.test(s)).sort().filter((_, i) => i % shards === shard);
      console.log(`[${who}] ${slabs.length} pages`);
      if (!slabs.length) note('navigation', 'load', 'no page found');
      for (const path of slabs) {
        if (Date.now() > deadline) { note(path.split('?')[0], 'load', 'not reached: the part ran out of time'); continue; }
        await slab(main, path);
        for (const t of await targets()) if (t.id !== main.id) await closeTarget(t.id);
        fs.writeFileSync(`${out}/${part}.json`, JSON.stringify({ findings, visited }, null, 1));
      }
      console.log(`[${who}] ${visited.length} pages visited`);
    } else if (mode === 'mobile') {
      await mobile(main);
    } else if (mode === 'join') {
      await join(main);
    } else if (mode === 'connect') {
      await require('./ecp_clickthrough_connect.js')(main, { open, selectRow, cmdlet, note, settle, check, openFrom, close, fill, until, targets, command, tool, PASSWORDS: JSON.parse(process.env.ECP_PASSWORDS) });
    } else if (mode === 'toggles') {
      await toggles(main);
    } else if (mode === 'flows') {
      await flows(main);
    } else if (mode === 'edit') {
      await edits(main);
    } else {
      const only = new RegExp(process.env.ECP_ONLY || '.', 'i');
      for (const k of KINDS.filter((k, i) => i % shards === shard && only.test(k.name))) {
        try { await crudOne(main, k); } catch (e) { note(k.name, 'crud', 'script failed: ' + e.message); }
        console.log(`[crud] done ${k.name}`);
      }
    }
  } catch (e) {
    note('script', mode, 'failed: ' + (e.stack || e).toString().slice(0, 400));
  } finally {
    chrome?.kill();
    await new Promise((r) => (chrome && chrome.exitCode === null ? chrome.once('exit', r) : r()));
    fs.writeFileSync(`${out}/${part}.json`, JSON.stringify({ findings, visited }, null, 1));
    fs.rmSync(prof, { recursive: true, force: true });
  }
  const unexpected = findings.filter((f) => !expected(f));
  console.log(`[${mode} ${who}] ${findings.length} findings, ${unexpected.length} unexpected`);
  process.exit(unexpected.length ? 1 : 0);
})();
