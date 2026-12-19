-- PidTagConversationIndex of a message, stamped at delivery (`ex_store::conversation::index`): the decoded
-- `Thread-Index` header when the message has one, otherwise the 22-byte index Exchange creates for a new conversation
-- (reserved 1, five FILETIME bytes, a GUID). ActiveSync exposes its components form (header + child blocks) and EWS
-- the whole value.
--
-- Adding a NULL column is quick; no row is rewritten. Rows delivered before this column keep NULL and readers fall
-- back to deriving the index from the message's `Thread-Index` header (or the received time), as they did before.
ALTER TABLE item ADD COLUMN conv_index BLOB;
