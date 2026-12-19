// Another mailbox opened in the client: `/mail/<address>/...` is the whole client for that mailbox (a shared mailbox
// the signed-in user has full access to), as Outlook on the web's "Open another mailbox" does it.

/** The router's base path and the address of the opened mailbox (null: the user's own). */
export interface MailboxRoute {
  base: string;
  address: string | null;
}

export function mailboxRoute(pathname: string): MailboxRoute {
  // The segment stays as it is in the address bar (the router compares it literally).
  const segment = /^\/mail\/([^/]+)/.exec(pathname)?.[1];
  if (segment) {
    try {
      const address = decodeURIComponent(segment);
      if (address.includes('@')) return { base: `/mail/${segment}`, address };
    } catch {
      // Not an address.
    }
  }
  return { base: '/mail', address: null };
}

/** The route of this page (fixed for its life: another mailbox opens in its own tab). */
export const currentMailbox: MailboxRoute = mailboxRoute(globalThis.location?.pathname ?? '/mail/');

/** Where the client opens `address`. */
export const mailboxUrl = (address: string) => `/mail/${encodeURIComponent(address).replace(/%40/g, '@')}/`;
