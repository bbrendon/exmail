//! The calendar folder of a mailbox as a list of [`CalendarItem`]s, and the writes the assistants make to it.

use ex_pim::CalendarItem;
use ex_store::{Flags, Folder, FolderRole, Item, NewItem, Result, Store};

/// A calendar item with the store item it lives in.
#[derive(Debug, Clone)]
pub struct Entry {
    pub item: Item,
    pub cal: CalendarItem,
}

pub fn is_calendar_class(class: &str) -> bool {
    class.eq_ignore_ascii_case(ex_pim::CLASS_APPOINTMENT) || class.to_ascii_lowercase().starts_with("ipm.appointment")
}

/// The calendar folder and its appointments.
pub async fn entries(store: &Store, account: i64) -> Result<(Folder, Vec<Entry>)> {
    let folder = store.folder_by_role(account, FolderRole::Calendar).await?;
    let items = store.items(account, folder.id).await?;
    let times = store.folder_item_times(account, folder.id).await?;
    let list = items
        .into_iter()
        .filter(|i| i.blob.is_none() && is_calendar_class(&i.item_class) && !i.flags.contains(Flags::ASSOCIATED))
        .map(|item| {
            let mut cal = CalendarItem::from_props(&item.props);
            cal.last_modified = times.get(&item.id).map(|t| t.modified);
            Entry { item, cal }
        })
        .collect();
    Ok((folder, list))
}

pub async fn create(store: &Store, account: i64, folder: i64, c: &CalendarItem) -> Result<Item> {
    create_indexed(store, account, folder, c, None).await
}

/// `create` with the conversation index of the meeting request the item is made from.
// The calendar item of an attendee carries the request's PidTagConversationIndex (lab: organizer item,
// request, attendee item and the answers' index all begin with the same 22 bytes).
pub async fn create_indexed(store: &Store, account: i64, folder: i64, c: &CalendarItem, conv_index: Option<Vec<u8>>) -> Result<Item> {
    let new = NewItem { item_class: ex_pim::CLASS_APPOINTMENT.to_owned(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: c.categories.clone() };
    match conv_index {
        Some(index) => store.create_item_with_conv_index(account, folder, new, Some(index)).await,
        None => store.create_item(account, folder, new).await,
    }
}

pub async fn save(store: &Store, account: i64, item: &Item, c: &CalendarItem) -> Result<Item> {
    store.update_props(account, item.id, &c.subject, &c.to_props()).await
}

/// Moves an item to Deleted Items; a hard delete when it is
/// there already.
pub async fn to_deleted(store: &Store, account: i64, item: &Item) -> Result<()> {
    let deleted = store.folder_by_role(account, FolderRole::DeletedItems).await?;
    if item.folder_id == deleted.id {
        store.delete_item(account, item.id).await
    } else {
        store.move_item(account, item.id, deleted.id).await.map(|_| ())
    }
}
