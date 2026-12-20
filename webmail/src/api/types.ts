// Shapes of exmail's /mail/api/v1 (crates/ex-webmail/src/api.rs), modelled on Microsoft Graph's mail resources.

export interface User {
  id: string;
  displayName: string;
  mail: string;
  userPrincipalName: string;
}

/**
 * `GET /config`: what the sign-in page needs. `oidc` is present when the identity provider is offered;
 * `passwordLogin` is false when it is the only way in (`[webmail] oidc_only`).
 */
export interface PublicConfig {
  productName: string;
  passwordLogin: boolean;
  oidc?: { name: string; loginUrl: string };
}

/** A mailbox other than the user's own (`GET /mailboxes`). */
export interface SharedMailbox {
  displayName: string;
  mail: string;
}

export interface Session {
  csrfToken: string;
  user: User;
}

export interface MailFolder {
  id: string;
  displayName: string;
  parentFolderId: string | null;
  childFolderCount: number;
  unreadItemCount: number;
  /** Inbox only: unread messages classified Other (the Other tab's count). */
  unreadOtherItemCount?: number;
  totalItemCount: number;
  sizeInBytes: number;
  isHidden: boolean;
  /** Lower-case well-known name (`inbox`, `sentitems`, ...), or null for a user folder. */
  wellKnownName: string | null;
  /** `#microsoft.graph.mailSearchFolder` for a search folder (shown below the `searchfolders` node). */
  '@odata.type'?: string;
}

/** Focused Inbox's two views (Graph's `inferenceClassificationType`). */
export type InferenceClass = 'focused' | 'other';

export interface Collection<T> {
  value: T[];
  '@odata.nextLink'?: string;
}

/** Graph's error body: `{"error":{"code":..,"message":..}}`. */
export interface ErrorBody {
  error?: { code?: string; message?: string };
}

export interface EmailAddress {
  name: string;
  address: string;
}

export interface Recipient {
  emailAddress: EmailAddress;
}

export type FlagStatus = 'notFlagged' | 'flagged' | 'complete';

/** A message as the list shows it (`GET /me/mailFolders/{id}/messages`). */
export interface MessageSummary {
  id: string;
  parentFolderId: string;
  conversationId: string;
  subject: string;
  bodyPreview: string;
  from: Recipient | null;
  toRecipients: Recipient[];
  receivedDateTime: string;
  sentDateTime: string | null;
  isRead: boolean;
  isDraft: boolean;
  flag: { flagStatus: FlagStatus };
  hasAttachments: boolean;
  importance: 'low' | 'normal' | 'high';
  /** The message class (`IPM.Note`, `IPM.Schedule.Meeting.Request`, ...). */
  itemClass?: string;
  /** Bytes; in a list sorted by size only. */
  size?: number;
  /** The first attachments, for the chips under a list row (size only when the server read the whole message). */
  attachmentPreviews?: AttachmentPreview[];
  /** Category names (the item's keywords Outlook, EWS and ActiveSync show as categories). */
  categories?: string[];
  /** Pinned (Exchange: PidTagRenewTime = 4500-09-01); the list shows pinned messages first. */
  isPinned?: boolean;
  /** In an ignored conversation (Deleted Items lists and conversation messages): "Stop ignoring" is offered. */
  isIgnored?: boolean;
  /** Focused Inbox's class of the message. */
  inferenceClassification?: InferenceClass;
  /** `<id>` of the message and of the one it answers (the thread's nodes). */
  internetMessageId?: string | null;
  parentInternetMessageId?: string | null;
}

/** A conversation of a folder (`GET /me/mailFolders/{id}/conversations`). */
export interface ConversationSummary {
  /** 32 hex digits (the store's conversation id; the messages' `conversationId`). */
  id: string;
  topic: string;
  lastDeliveredDateTime: string;
  hasAttachments: boolean;
  /** Senders of the whole conversation, newest first. */
  uniqueSenders: string[];
  /** Messages and unread messages in this folder. */
  messageCount: number;
  unreadCount: number;
  /** Messages in the mailbox's conversation (Sent Items too; not Deleted Items or Junk Email). */
  globalMessageCount: number;
  globalUnreadCount: number;
  /** The conversation's messages in this folder, newest first. */
  messageIds: string[];
  /** The newest of them, with the conversation's flag and categories. */
  message: MessageSummary;
  /** Of the messages in this folder together; in a list sorted by size / by importance only. */
  size?: number;
  importance?: MessageSummary['importance'];
}

/** A category of the master list (`/me/outlook/masterCategories`, Graph's outlookCategory). */
export interface MasterCategory {
  id: string;
  displayName: string;
  /** `none` or `preset0`..`preset24`. */
  color: string;
}

export interface AttachmentPreview {
  name: string;
  contentType: string;
  size: number | null;
}

export interface Attachment {
  id: string;
  name: string;
  contentType: string;
  size: number;
  isInline: boolean;
}

/** A whole message (`GET /me/messages/{id}`); the HTML body is already filtered by the server. */
export interface Message extends MessageSummary {
  body: { contentType: 'html' | 'text'; content: string };
  hasBlockedImages: boolean;
  ccRecipients: Recipient[];
  bccRecipients: Recipient[];
  replyTo: Recipient[];
  attachments: Attachment[];
  sensitivity?: Sensitivity;
  isDeliveryReceiptRequested?: boolean;
  isReadReceiptRequested?: boolean;
  /** The sender asked for a read receipt that was neither sent nor refused yet. */
  readReceiptPending?: boolean;
  /** A draft's scheduled send time (ISO, UTC), from the server. */
  deferredSendTime?: string | null;
}

export type Sensitivity = 'normal' | 'personal' | 'private' | 'confidential';

/** What PATCH /me/messages/{id} changes. */
export interface MessagePatch {
  isRead?: boolean;
  /** `flagged` takes the follow-up start and due dates (dateTimeTimeZone, UTC). */
  flag?: { flagStatus: FlagStatus; startDateTime?: { dateTime: string; timeZone: string }; dueDateTime?: { dateTime: string; timeZone: string } };
  isPinned?: boolean;
  categories?: string[];
  /** A flag reminder (PidLidReminderSet/Time); `null` removes it. */
  reminderDateTime?: { dateTime: string; timeZone: string } | null;
  /** Move to Focused / Other. */
  inferenceClassification?: InferenceClass;
}
