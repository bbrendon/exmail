// New / Edit contact list (365: owamail locale "New contact list", "Edit contact list", "Contact list name",
// "Type contact list name", "Couldn't save contact list.", "The contact list must have at least one contact/email address").

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Field, Input, MessageBar, MessageBarBody, Text, Textarea } from '@fluentui/react-components';
import { useState } from 'react';
import type { EmailAddress } from '../../api/types';
import { PeoplePicker } from '../PeoplePicker';
import type { ContactList } from './api';

export interface ListEditorProps {
  /** The list to edit (with its members), or null for a new one. */
  list: ContactList | null;
  onSave: (name: string, members: EmailAddress[], description: string) => Promise<void>;
  onClose: () => void;
}

export function ListEditor({ list, onSave, onClose }: ListEditorProps) {
  const [name, setName] = useState(list?.displayName ?? '');
  const [description, setDescription] = useState(list?.description ?? '');
  const [members, setMembers] = useState<EmailAddress[]>((list?.members ?? []).map((m) => ({ name: m.name, address: m.address })));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (!name.trim()) return setError('Add a name for the contact list');
    if (members.length === 0) return setError('The contact list must have at least one contact/email address');
    setBusy(true);
    try {
      await onSave(name.trim(), members, description.trim());
    } catch (e) {
      setBusy(false);
      setError(e instanceof Error && e.message ? e.message : "Couldn't save contact list.");
    }
  };

  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: '640px' }}>
        <DialogBody>
          <DialogTitle>{list ? 'Edit contact list' : 'New contact list'}</DialogTitle>
          <DialogContent style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            {/* 365's dialog: the explanation (`B_JZu` "Create a new contact list.") left of the fields; the note is ours. */}
            <Text>Create a new contact list. A contact list sends one message to everyone in it.</Text>
            <Field label="Contact list name" required>
              <Input value={name} placeholder="Type contact list name" maxLength={255} onChange={(_, d) => setName(d.value)} autoFocus />
            </Field>
            <Field label="Description">
              <Textarea value={description} placeholder="Add a description" maxLength={4096} resize="vertical" onChange={(_, d) => setDescription(d.value)} />
            </Field>
            <Field label="Add recipients" required>
              <PeoplePicker value={members} onChange={setMembers} label="Add members" placeholder="Add members" />
            </Field>
            <Text size={200}>Note: The email addresses in a contact list are not connected to your saved contacts.</Text>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={busy} onClick={() => void submit()}>
              {list ? 'Save' : 'Create'}
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
