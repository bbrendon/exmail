//! Code behind of `bulkeditmailbox.xaml` (`Class BulkEditMailboxCodeBehind`).

use super::Engine;
use crate::ddi::value::V;

impl Engine<'_> {
    pub(crate) fn expected_delegation_events(&self) -> usize {
        let count = |n: &str| match self.input.get(n) {
            V::List(l) => l.len(),
            V::Null => 0,
            _ => 1,
        };
        let full = count("FullAccessPermissionsAdded") + count("FullAccessPermissionsRemoved");
        let mut per = full.saturating_mul(4) + count("SendAsPermissionsAdded") + count("SendAsPermissionsRemoved");
        per += usize::from(count("GrantSendOnBehalfToAdded") > 0) + usize::from(count("GrantSendOnBehalfToRemoved") > 0);
        per.saturating_mul(count("Identity"))
    }
}
