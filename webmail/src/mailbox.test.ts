import { describe, expect, it } from 'vitest';
import { mailboxRoute, mailboxUrl } from './mailbox';

describe('mailboxRoute', () => {
  it('is the own mailbox for every route of the client', () => {
    for (const p of ['/mail', '/mail/', '/mail/inbox', '/mail/inbox/id/5', '/mail/folder/7', '/mail/%zz/']) {
      expect(mailboxRoute(p)).toEqual({ base: '/mail', address: null });
    }
  });

  it('reads an address from the first segment, encoded or not', () => {
    expect(mailboxRoute('/mail/engbox@example.com/inbox/id/5')).toEqual({ base: '/mail/engbox@example.com', address: 'engbox@example.com' });
    expect(mailboxRoute('/mail/engbox%40example.com')).toEqual({ base: '/mail/engbox%40example.com', address: 'engbox@example.com' });
  });

  it('round-trips the address of a link', () => {
    for (const a of ['engbox@example.com', "o'brien+x/y@example.com"]) expect(mailboxRoute(mailboxUrl(a)).address).toBe(a);
  });
});
