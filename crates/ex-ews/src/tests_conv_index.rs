//! The stored conversation id (`item.conv_id`) is only an accelerator: FindConversation and GetConversationItems answer
//! byte for byte the same whether every id is stored (fast paths), some are pending (mixed) or none is (a store from
//! before the column, answered by hashing subjects and reading the whole folder).

use crate::tests::{all, call, env};
use ex_store::fixture::{self, FixtureSpec};
use ex_store::{Flags, FolderRole};

const FIND_ALL: &str = r#"<t:BaseShape>AllProperties</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="conversation:LastModifiedTime"/><t:FieldURI FieldURI="conversation:GlobalItemIds"/><t:FieldURI FieldURI="conversation:Preview"/></t:AdditionalProperties>"#;

fn find(folder: &str, shape: &str, attrs: &str, extra: &str) -> String {
    format!(
        r#"<m:FindConversation{attrs}><m:ConversationShape>{shape}</m:ConversationShape>{extra}<m:ParentFolderId><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderId></m:FindConversation>"#
    )
}

fn paged(offset: usize, max: usize) -> String {
    format!(r#"<m:IndexedPageItemView MaxEntriesReturned="{max}" Offset="{offset}" BasePoint="Beginning"/>"#)
}

fn sorted(desc: bool) -> String {
    format!(r#"<m:SortOrder><t:FieldOrder Order="{}"><t:FieldURI FieldURI="conversation:LastDeliveryTime"/></t:FieldOrder></m:SortOrder>"#, if desc { "Descending" } else { "Ascending" })
}

/// Every request of the comparison, answered in the store's current state.
async fn answers(e: &crate::tests::Env) -> Vec<String> {
    let mut reqs: Vec<String> = Vec::new();
    for folder in ["inbox", "sentitems", "deleteditems"] {
        reqs.push(find(folder, FIND_ALL, "", ""));
        reqs.push(find(folder, FIND_ALL, "", &paged(0, 10)));
        reqs.push(find(folder, FIND_ALL, "", &paged(7, 13)));
        reqs.push(find(folder, FIND_ALL, "", &(paged(3, 5) + &sorted(false))));
        reqs.push(find(folder, FIND_ALL, "", &(paged(0, 8) + &sorted(true))));
        reqs.push(find(folder, FIND_ALL, r#" ViewFilter="Unread""#, &paged(2, 9)));
        reqs.push(find(folder, FIND_ALL, r#" ViewFilter="Flagged""#, &paged(0, 50)));
        reqs.push(find(folder, "<t:BaseShape>IdOnly</t:BaseShape>", "", &paged(100000, 5)));
    }
    // GetConversationItems for the conversations of the first pages.
    let (d, _) = call(e, &find("inbox", "<t:BaseShape>IdOnly</t:BaseShape>", "", &paged(0, 30))).await;
    let mut ids: Vec<String> = all(&d, "ConversationId").iter().map(|n| n.attr("Id").unwrap_or_default().to_owned()).collect();
    let (d, _) = call(e, &find("sentitems", "<t:BaseShape>IdOnly</t:BaseShape>", "", &paged(0, 15))).await;
    ids.extend(all(&d, "ConversationId").iter().map(|n| n.attr("Id").unwrap_or_default().to_owned()));
    assert!(!ids.is_empty());
    for id in ids {
        reqs.push(format!(
            r#"<m:GetConversationItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:Conversations><t:Conversation><t:ConversationId Id="{id}"/></t:Conversation></m:Conversations></m:GetConversationItems>"#
        ));
        reqs.push(format!(
            r#"<m:GetConversationItems><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:FoldersToIgnore><t:DistinguishedFolderId Id="sentitems"/></m:FoldersToIgnore><m:MaxItemsToReturn>3</m:MaxItemsToReturn><m:SortOrder>DateOrderAscending</m:SortOrder><m:Conversations><t:Conversation><t:ConversationId Id="{id}"/></t:Conversation></m:Conversations></m:GetConversationItems>"#
        ));
    }
    let mut out = Vec::new();
    for r in reqs {
        let (_, text) = call(e, &r).await;
        out.push(text);
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conversation_answers_do_not_depend_on_the_stored_ids() {
    let e = env().await;
    let store = e.state.store.clone();
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let f = fixture::populate(&store, a.id, "alice@example.test", &FixtureSpec::small()).await.unwrap();
    let inbox = f.inbox;
    let junk = store.folder_by_role(a.id, FolderRole::JunkEmail).await.unwrap().id;

    // Moves, copies, deletes, flag changes, hidden (associated) items, a changed subject and a message of a conversation
    // that exists only in Junk Email.
    let items = store.items(a.id, inbox).await.unwrap();
    for (n, it) in items.iter().enumerate().take(60) {
        match n % 6 {
            0 => drop(store.move_item(a.id, it.id, f.archive).await.unwrap()),
            1 => drop(store.copy_item(a.id, it.id, f.sent).await.unwrap()),
            2 => store.delete_item(a.id, it.id).await.unwrap(),
            3 => drop(store.set_flags(a.id, it.id, Flags(it.flags.0 ^ Flags::SEEN.0), None).await.unwrap()),
            4 => drop(store.move_item(a.id, it.id, junk).await.unwrap()),
            _ => {}
        }
    }
    let raw = |subject: &str, mid: &str| format!("From: x@example.test\r\nTo: alice@example.test\r\nSubject: {subject}\r\nMessage-ID: <{mid}@t>\r\n\r\nbody\r\n").into_bytes();
    store.append_message(a.id, inbox, &raw("hidden fai", "h1"), Flags(Flags::ASSOCIATED.0), &[], None).await.unwrap();
    store.append_message(a.id, junk, &raw("Only in junk", "j1"), Flags(0), &[], None).await.unwrap();
    store.append_message(a.id, inbox, &raw("RE: Re: only in junk", "j2"), Flags(0), &[], None).await.unwrap();
    store.append_message(a.id, inbox, &raw("FWD: MIXED Case Topic", "m1"), Flags(0), &[], None).await.unwrap();
    store.append_message(a.id, f.sent, &raw("mixed case topic", "m2"), Flags(0), &[], None).await.unwrap();
    let victim = store.items(a.id, f.sent).await.unwrap().into_iter().next().unwrap();
    store.update_message(a.id, victim.id, ex_store::MessageUpdate { raw: Some(raw("A changed subject", "c1")), ..Default::default() }).await.unwrap();

    // Mixed: inserted rows have their id, the one whose subject changed is pending.
    assert!(store.conversations_pending().await.unwrap() >= 1);
    let mixed = answers(&e).await;
    // Complete.
    while store.backfill_conversations(50).await.unwrap() > 0 {}
    assert_eq!(store.conversations_pending().await.unwrap(), 0);
    let full = answers(&e).await;
    // None stored: the state of a store migrated from before the column.
    fixture::clear_conversation_ids(&store).await.unwrap();
    let none = answers(&e).await;
    assert_eq!(mixed.len(), full.len());
    for (i, ((m, f), n)) in mixed.iter().zip(&full).zip(&none).enumerate() {
        assert_eq!(m, n, "request {i}: mixed state differs from the state without stored ids");
        assert_eq!(f, n, "request {i}: stored ids change the answer");
    }
    // The comparison is not vacuous.
    assert!(full.iter().any(|t| t.contains("ConversationNode")));
    assert!(full.iter().any(|t| t.contains("TotalConversationsInView")));
}
