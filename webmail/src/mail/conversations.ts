// Conversation view (Outlook's default): the list shows one row per conversation of the folder, represented by the
// newest of its messages there; the chevron shows every message of the conversation (Sent Items too); the reading pane
// shows them as stacked cards. Server: crates/ex-webmail/src/conversations.rs. Pure logic plus the two calls;
// unit-tested in conversations.test.ts.

import type { ApiClient } from '../api/client';
import type { Collection, ConversationSummary, MessagePatch, MessageSummary } from '../api/types';

const enc = encodeURIComponent;

/** Messages of one conversation the reading pane loads (the server allows 100). */
export const THREAD_TOP = 100;

export interface ConversationInfo {
  id: string;
  messageCount: number;
  unreadCount: number;
  globalMessageCount: number;
  uniqueSenders: string[];
  /** The conversation's messages in the folder, newest first (the row's actions act on all of them). */
  messageIds: string[];
  /** In a list sorted by size / by importance. */
  size?: number;
  importance?: MessageSummary['importance'];
}

/** A row of the list: a message, which in conversation view stands for its conversation. */
export type ListMessage = MessageSummary & { conversation?: ConversationInfo };

export class ConversationApi {
  constructor(private readonly api: ApiClient) {}

  /** One page of a folder's conversations, newest first unless `view` (listView.ts `viewQuery`) says otherwise. */
  conversations(folder: string, top = 50, view = ''): Promise<Collection<ConversationSummary>> {
    return this.api.request<Collection<ConversationSummary>>(`/me/mailFolders/${enc(folder)}/conversations?$top=${top}${view}`);
  }

  /** The conversation's messages newest first (read from `folder`, whose own messages count even in Deleted Items). */
  async thread(id: string, folder?: string, includeDeleted = false): Promise<MessageSummary[]> {
    const f = (folder ? `&folderId=${enc(folder)}` : '') + (includeDeleted ? '&includeDeleted=true' : '');
    const page = await this.api.request<Collection<MessageSummary>>(`/me/conversations/${enc(id)}/messages?$top=${THREAD_TOP}${f}`);
    return page.value;
  }

  /** Outlook's Ignore (`true`: the conversation and its future messages go to Deleted Items) / Stop ignoring. */
  ignore(id: string, ignore: boolean): Promise<{ id: string; isIgnored: boolean; movedCount: number }> {
    return this.api.request(`/me/conversations/${enc(id)}/ignore`, { method: 'POST', body: { ignore } });
  }

  markAsJunk(id: string): Promise<MessageSummary> {
    return this.api.request<MessageSummary>(`/me/messages/${enc(id)}/markAsJunk`, { method: 'POST' });
  }

  markAsNotJunk(id: string): Promise<MessageSummary> {
    return this.api.request<MessageSummary>(`/me/messages/${enc(id)}/markAsNotJunk`, { method: 'POST' });
  }
}

/** The list row of a conversation: its newest message in the folder, read when all of its messages there are. */
export function rowFromConversation(c: ConversationSummary): ListMessage {
  return {
    ...c.message,
    isRead: c.unreadCount === 0,
    hasAttachments: c.hasAttachments || c.message.hasAttachments,
    conversation: {
      id: c.id,
      messageCount: c.messageCount,
      unreadCount: c.unreadCount,
      globalMessageCount: c.globalMessageCount,
      uniqueSenders: c.uniqueSenders,
      messageIds: c.messageIds.length ? c.messageIds : [c.message.id],
      size: c.size,
      importance: c.importance,
    },
  };
}

/** The messages a row stands for. */
export function rowMessageIds(m: ListMessage): string[] {
  return m.conversation ? m.conversation.messageIds : [m.id];
}

/** The message ids an action on these rows acts on (a conversation row: all its messages in the folder). */
export function expandIds(rows: readonly ListMessage[], ids: readonly string[]): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const id of ids) {
    const row = rows.find((r) => r.id === id);
    for (const x of row ? rowMessageIds(row) : [id]) {
      if (!seen.has(x)) {
        seen.add(x);
        out.push(x);
      }
    }
  }
  return out;
}

/** The row an open message belongs to: the row itself, a message of its conversation in the folder, or one of its
 * conversation's messages elsewhere (a loaded thread). */
export function rowOf(rows: readonly ListMessage[], threads: Readonly<Record<string, readonly MessageSummary[] | undefined>>, id: string | undefined): ListMessage | undefined {
  if (!id) return undefined;
  return (
    rows.find((r) => r.id === id) ??
    rows.find((r) => r.conversation?.messageIds.includes(id)) ??
    rows.find((r) => r.conversation && threads[r.conversation.id]?.some((m) => m.id === id))
  );
}

/** A conversation is worth expanding when it has more than one message in the mailbox. */
export function canExpand(m: ListMessage): boolean {
  return !!m.conversation && Math.max(m.conversation.globalMessageCount, m.conversation.messageCount) > 1;
}

/** The cards open at first: the chosen message (else the newest) and every unread one. */
export function initialExpanded(thread: readonly MessageSummary[], focusId: string | undefined): Set<string> {
  const open = new Set<string>();
  const focus = thread.find((m) => m.id === focusId) ?? thread[0];
  if (focus) open.add(focus.id);
  for (const m of thread) if (!m.isRead) open.add(m.id);
  return open;
}

/** A local change on a list row; a conversation row's read state covers all of its messages in the folder. */
export function patchRow(m: ListMessage, patch: MessagePatch): ListMessage {
  const next: ListMessage = {
    ...m,
    ...(patch.isRead !== undefined && { isRead: patch.isRead }),
    ...(patch.flag && { flag: patch.flag }),
    ...(patch.isPinned !== undefined && { isPinned: patch.isPinned }),
    ...(patch.categories && { categories: patch.categories }),
  };
  if (m.conversation && patch.isRead !== undefined) next.conversation = { ...m.conversation, unreadCount: patch.isRead ? 0 : m.conversation.messageCount };
  return next;
}

/** A local change on the messages of a loaded thread. */
export function patchThread(thread: readonly MessageSummary[], ids: ReadonlySet<string>, patch: MessagePatch): MessageSummary[] {
  return thread.map((m) =>
    ids.has(m.id)
      ? { ...m, ...(patch.isRead !== undefined && { isRead: patch.isRead }), ...(patch.flag && { flag: patch.flag }), ...(patch.isPinned !== undefined && { isPinned: patch.isPinned }), ...(patch.categories && { categories: patch.categories }) }
      : m,
  );
}

/** The topic of a subject (Exchange's `PidTagConversationTopic`: one prefix like "RE: " cut off). */
export function topicOf(subject: string): string {
  const m = /^\p{L}{1,3}: /u.exec(subject);
  return m ? subject.slice(m[0].length) : subject;
}
