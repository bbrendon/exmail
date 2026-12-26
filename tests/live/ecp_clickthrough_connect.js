// The `connect` part of ecp_clickthrough.js: whole-mailbox Delete and Disable of the recipient lists, "Connect a mailbox"
// and its wizard, as a member of Organization Management. Every step is checked by cmdlet and by opening the mailbox (IMAP).
const tls = require('tls');

const COMMANDS = (re) => `(() => { const m = __modal(); if (!m) return false; const b = [...m.querySelectorAll('a, button, input[type=button], [role=button]')].filter((b) => b.offsetParent).find((b) => ${re}.test((b.value || b.textContent).trim())); if (b) b.click(); return !!b; })()`;
const TEXT = `(() => { const m = __modal(); return m ? m.textContent.replace(/\\s+/g, ' ').trim().slice(0, 400) : ''; })()`;

// The number of messages in the INBOX of `address`, or null when the logon is refused.
function inbox(address, password) {
  const port = Number(/^\s*imaps\s*=\s*"[^"]*:(\d+)"/m.exec(require('fs').readFileSync(process.env.ECP_CONFIG, 'utf8'))[1]);
  return new Promise((resolve) => {
    let text = '';
    let step = 0;
    const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false });
    const done = (v) => { socket.destroy(); resolve(v); };
    socket.setTimeout(30000, () => done(null));
    socket.on('error', () => done(null));
    socket.on('data', (d) => {
      text += d;
      if (step === 0 && /^\* OK/m.test(text)) { step = 1; socket.write(`a LOGIN "${address}" "${password}"\r\n`); }
      if (step === 1 && /^a (OK|NO|BAD)/m.test(text)) { if (!/^a OK/m.test(text)) return done(null); step = 2; socket.write('b SELECT INBOX\r\n'); }
      if (step === 2 && /^b (OK|NO|BAD)/m.test(text)) done(Number((/^\* (\d+) EXISTS/m.exec(text) || [])[1] ?? NaN));
    });
  });
}

module.exports = async function connect(main, h) {
  const { open, selectRow, cmdlet, note, settle, check, openFrom, close, fill, until, targets, command, tool, PASSWORDS } = h;
  const LISTS = { user: '/ecp/UsersGroups/Mailboxes.slab', shared: '/ecp/UsersGroups/SharedMailboxes.slab', room: '/ecp/UsersGroups/ResourceMailboxes.slab', page: '/ecp/UsersGroups/DisconnectedMailbox.slab' };
  const show = (path) => open(main, path + '?showhelp=false');
  const mailbox = (who) => cmdlet('Get-Mailbox', who, '--fl', 'DisplayName,PrimarySmtpAddress,RecipientTypeDetails');
  const rows = () => main.eval(`__rows().map((r) => r.textContent.replace(/\\s+/g, ' ').trim())`);
  const has = async (name) => (await rows()).some((t) => t.includes(name));
  const holds = async (address, password, where) => {
    const n = await inbox(address, password);
    if (n !== 1) note(where, 'open the mailbox', `the INBOX of ${address} has ${n} messages`);
  };

  // Delete or Disable of the list `list`: the confirmation, and the list afterwards. `refused` is the error expected.
  async function removal(list, name, title, refused) {
    const where = `${list} ${title} ${name}`;
    await show(LISTS[list]);
    if (!(await selectRow(main, where, name))) return;
    const clicked = await main.eval(`(() => { let b = __toolbar().find((a) => /^${title}/i.test(__label(a))); if (!b) return false; __click(b); return true; })()`);
    if (!clicked) {
      // under "More"
      await main.eval(`(() => { const b = __toolbar().find((a) => /^more$/i.test(__label(a))); if (b) __click(b); })()`);
      const item = `__all('[role=menuitem], [class*=Menu] a, [class*=menu] a, [class*=Menu] li').find((e) => /^${title}/i.test(__label(e)))`;
      if (!(await until(() => main.eval(`(() => { const e = ${item}; if (!e) return false; __click(e); return true; })()`), 15000))) return note(where, title, 'no such command');
    }
    if (!(await until(() => main.eval('!!__modal()'), 30000))) return note(where, title, 'no confirmation');
    console.log(`[connect] ${where}: ${await main.eval(TEXT)}`);
    await main.eval(COMMANDS('/^(yes|ok)$/i'));
    await settle(main);
    if (refused) {
      const got = await until(async () => { const t = await main.eval(TEXT); return refused.test(t) ? t : null; }, 30000);
      if (!got) note(where, title, 'not refused: ' + (await main.eval(TEXT)));
      else console.log(`[connect] ${where}: ${got}`);
      await main.eval(COMMANDS('/^(ok|close)$/i'));
      if (!(await has(name))) note(where, title, 'the refused mailbox left the list');
      return;
    }
    await check(main, where, title);
    await show(LISTS[list]);
    if (await has(name)) note(where, title, 'still listed');
  }

  // The page's Connect on the row `name`: the message box's text.
  async function connectCommand(name, where) {
    await show(LISTS.page);
    if (!(await selectRow(main, where, name))) return null;
    if (!(await main.eval(`(() => { const b = __toolbar().find((a) => /^connect/i.test(__label(a))); if (!b) return false; __click(b); return true; })()`))) { note(where, 'connect', 'no Connect command'); return null; }
    if (!(await until(() => main.eval('!!__modal()'), 30000))) { note(where, 'connect', 'no message'); return null; }
    const text = await main.eval(TEXT);
    console.log(`[connect] ${where}: ${text}`);
    return text;
  }

  // "Yes" of the question of a disabled user's mailbox.
  async function yes(name) {
    const where = `connect ${name}`;
    const text = await connectCommand(name, where);
    if (text === null) return;
    if (!/do you want to connect this mailbox to the user account/i.test(text)) return note(where, 'connect', 'not asked: ' + text);
    await main.eval(COMMANDS('/^(yes|connect)/i'));
    await settle(main);
    if (!(await until(async () => !(await has(name)), 30000))) note(where, 'connect', 'still listed: ' + (await main.eval(TEXT)));
  }

  // The wizard, opened from the message box: `type` of the first step, then the suggested user or a typed address.
  async function wizard(name, type, address, expected) {
    const where = `wizard ${name}${address ? ' as ' + address : ''}`;
    if ((await connectCommand(name, where)) === null) return;
    const dlg = await openFrom(main, `(() => { const m = __modal(); return m && [...m.querySelectorAll('a, button, input[type=button], [role=button]')].filter((b) => b.offsetParent).find((b) => /different user account/i.test((b.value || b.textContent))); })()`);
    if (!dlg || !dlg.ws) return note(where, 'open', 'no wizard window');
    try {
      const button = (re) => `__all('a, button, input[type=button]').find((b) => ${re}.test((b.value || b.textContent).trim()) && !b.disabled)`;
      const click = async (expression) => { const ok = await until(() => dlg.eval(`(() => { const e = ${expression}; if (!e) return false; __click(e); return true; })()`), 15000); await settle(dlg); if (!ok) note(where, 'wizard', 'no ' + expression); return ok; };
      console.log(`[connect] ${where}: step 1 ${await dlg.eval(`__all('input[type=radio]').map((r) => r.value + (r.checked ? '*' : '')).join(' ')`)}`);
      await click(`__all('input[type=radio][value=${type}]')[0]`);
      await click(button('/^next/i'));
      const step = await dlg.eval(`document.body.innerText.replace(/\\s+/g, ' ').trim().slice(0, 500)`);
      console.log(`[connect] ${where}: step 2 ${step}`);
      if (await dlg.eval('!!__modal()')) { note(where, 'wizard', 'message: ' + (await dlg.eval(TEXT))); await dlg.eval(COMMANDS('/^ok$/i')); }
      if (address) {
        await dlg.eval(`(() => { const r = __all('input[value=CustomizeUserOption]')[0]; if (r && !r.checked) r.click(); })()`);
        await settle(dlg);
        if (!(await fill(dlg, 'pickerUser', address))) note(where, 'wizard', 'no user box');
      } else if (!/Choose a user account/.test(step)) note(where, 'wizard', 'no suggested user');
      await settle(dlg);
      await click(button('/^finish/i'));
      const closed = await until(async () => {
        if (!(await targets()).some((t) => t.id === dlg.id)) return 'closed';
        const t = await dlg.eval(TEXT);
        if (/completed successfully/i.test(t)) return 'closed';
        return t && !/^(Saving|Processing)/.test(t) ? t : null;
      }, 60000);
      if (expected) {
        if (!expected.test(closed || '')) note(where, 'finish', 'not refused: ' + closed);
        else console.log(`[connect] ${where}: ${closed}`);
      } else if (closed !== 'closed') note(where, 'finish', 'not saved: ' + closed + ' ' + dlg.events.join('; '));
      for (const e of dlg.events.splice(0)) note(where, 'finish', e);
    } finally {
      await close(dlg);
    }
    await settle(main);
  }

  const P = PASSWORDS;
  // disable and connect again: a user's mailbox (the question), a shared one (the wizard's suggestion)
  await removal('user', 'ZZ Dora', 'Disable');
  if ((await inbox('zzdora@example.com', P.zzdora)) !== null) note('connect', 'Disable', 'the disabled mailbox still logs on');
  await yes('ZZ Dora');
  if (!/UserMailbox/.test(mailbox('zzdora@example.com') || '')) note('connect', 'ZZ Dora', 'not connected: ' + mailbox('zzdora@example.com'));
  await holds('zzdora@example.com', P.zzdora, 'connect ZZ Dora');

  await removal('shared', 'ZZ Sales', 'Disable');
  // (as a user mailbox there is no suggestion, and its own address typed is refused)
  await wizard('ZZ Sales', 'UserMailbox', 'zzsales@example.com', /must be logon-enabled/);
  await wizard('ZZ Sales', 'SharedMailbox', null);
  if (!/SharedMailbox/.test(mailbox('zzsales@example.com') || '')) note('connect', 'ZZ Sales', 'not a shared mailbox: ' + mailbox('zzsales@example.com'));
  if (!(cmdlet('Get-MailboxStatistics', 'zzsales@example.com', '--fl', 'ItemCount') || '').match(/ItemCount\s*:\s*[1-9]/)) note('connect', 'ZZ Sales', 'the mail is gone');

  // delete, connect under the old address and under another one
  await removal('user', 'ZZ Emil', 'Delete');
  await wizard('ZZ Emil', 'UserMailbox', 'zzemil@example.com');
  if (!mailbox('zzemil@example.com')) note('connect', 'ZZ Emil', 'not connected');
  await removal('user', 'ZZ Frida', 'Delete');
  await wizard('ZZ Frida', 'UserMailbox', 'alice@example.com', /mail-disabled/);
  await wizard('ZZ Frida', 'UserMailbox', 'zzfreya@example.com');
  if (!(mailbox('zzfreya@example.com') || '').includes('ZZ Frida')) note('connect', 'ZZ Frida', 'not connected under the other address');
  if (mailbox('zzfrida@example.com')) note('connect', 'ZZ Frida', 'the old address is still a recipient');
  if (!(cmdlet('Get-MailboxStatistics', 'zzfreya@example.com', '--fl', 'ItemCount') || '').match(/ItemCount\s*:\s*[1-9]/)) note('connect', 'ZZ Frida', 'the mail is gone');

  // rooms: Delete only
  await removal('room', 'ZZ Attic', 'Delete');
  await wizard('ZZ Attic', 'RoomMailbox', 'zzattic@example.com');
  if (!/RoomMailbox/.test(mailbox('zzattic@example.com') || '')) note('connect', 'ZZ Attic', 'not a room: ' + mailbox('zzattic@example.com'));

  // an archive disabled and connected again (the details pane's links)
  const archive = () => cmdlet('Get-Mailbox', 'zzdora@example.com', '--fl', 'ArchiveStatus,ArchiveGuid') || '';
  cmdlet('Enable-Mailbox', 'zzdora@example.com', '-Archive');
  const guid = (/ArchiveGuid\s*:\s*(\S+)/.exec(archive()) || [])[1];
  for (const [link, on] of [['disableArchiveSwitch_button', false], ['enableArchivePopup_button', true]]) {
    await show(LISTS.user);
    if (!(await selectRow(main, 'archive', 'ZZ Dora'))) break;
    const edit = await openFrom(main, tool('/^edit/i'));
    if (!edit || !edit.ws) { note('archive', 'Edit', 'no window'); break; }
    await edit.eval(`(() => { const s = __all('a, [role=tab]').find((e) => /mailbox features/i.test(e.textContent)); if (s) __click(s); })()`);
    await settle(edit);
    await command(edit, link, 'archive of ZZ Dora');
    await close(edit);
    if (/ArchiveStatus\s*:\s*None/.test(archive()) === on && /ArchiveGuid\s*:\s*0{8}/.test(archive()) === on) note('archive', link, 'no change: ' + archive());
  }
  if (!guid || !archive().includes(guid)) note('archive', 'connect', `not the archive it had (${guid}): ${archive()}`);

  // the page from the list's "More" menu
  await show(LISTS.user);
  await main.eval(`(() => { const b = __toolbar().find((a) => /^more$/i.test(__label(a))); if (b) __click(b); })()`);
  const page = await openFrom(main, `__all('[role=menuitem], [class*=Menu] a, [class*=menu] a, [class*=Menu] li').find((e) => /^connect a mailbox/i.test(__label(e)))`);
  if (!page || !page.ws) note(LISTS.user, 'connect a mailbox', 'no window');
  else {
    if (!(await until(() => page.eval(`/Select server/.test(document.body.innerText)`), 15000))) note(LISTS.page, 'open', 'the window shows no list');
    for (const e of page.events.splice(0)) note(LISTS.page, 'open', e);
    await close(page);
  }

  // a held mailbox is neither deleted nor disabled
  cmdlet('Set-Mailbox', 'zzdora@example.com', '-LitigationHoldEnabled', '$true');
  await removal('user', 'ZZ Dora', 'Delete', /because it is on litigation hold/);
  await removal('user', 'ZZ Dora', 'Disable', /because it is on litigation hold/);
  await holds('zzdora@example.com', P.zzdora, 'held ZZ Dora');

  // the headers of the page's list stand over their columns, and no field is without a label
  await show(LISTS.page);
  for (const list of (await main.eval('__misaligned()')) || []) note(LISTS.page, 'columns', list);
  for (const field of (await main.eval('__unlabelled()')) || []) note(LISTS.page, 'load', 'unlabelled field ' + field.slice(-60));
  console.log('[connect] done');
};
