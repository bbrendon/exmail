//! Saving the OOF settings writes the `IPM.Microsoft.OOF.UserOofSettings` message of the mailbox root

use ex_pim::{Audience, OOF_SETTINGS_CLASS as SETTINGS_CLASS, Oof, OofState};
use ex_store::{FolderRole, Store};

#[tokio::test]
async fn saving_the_settings_writes_the_fai_message_in_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let mut oof = Oof { state: OofState::Enabled, internal_reply: "<p>In &amp; out</p>".into(), external_reply: "Away".into(), external_audience: Audience::Known, ..Default::default() };
    oof.save(&s, a.id).await.unwrap();
    oof.internal_reply = "<p>Back soon</p>".into();
    oof.save(&s, a.id).await.unwrap();
    let fai: Vec<_> = s.items_filtered(a.id, root.id, Some(true)).await.unwrap().into_iter().filter(|i| i.item_class == SETTINGS_CLASS).collect();
    assert_eq!(fai.len(), 1);
    let body = s.item_overlay(a.id, fai[0].id).await.unwrap().into_iter().find(|b| b.tag == 0x1000_001F).unwrap();
    let units: Vec<u16> = body.value.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let xml = String::from_utf16(&units[..units.len() - 1]).unwrap();
    assert!(xml.contains("<OofState>Enabled</OofState>") && xml.contains("<ExternalAudience>Known</ExternalAudience>"), "{xml}");
    assert!(xml.contains("<InternalReply><Message>&lt;p&gt;Back soon&lt;/p&gt;</Message></InternalReply>"), "{xml}");
    // The account config stays the source of truth.
    assert_eq!(Oof::load(&s, a.id).await.unwrap().internal_reply, "<p>Back soon</p>");
}

#[tokio::test]
async fn saving_the_settings_logs_to_the_oof_rules_log_message() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap();
    let mut oof = Oof { state: OofState::Enabled, internal_reply: "Away".into(), ..Default::default() };
    for _ in 0..30 {
        oof.save(&s, a.id).await.unwrap();
    }
    let logs: Vec<_> = s.items_filtered(a.id, root.id, Some(true)).await.unwrap().into_iter().filter(|i| i.item_class == "IPM.Microsoft.OOFRules.Log").collect();
    assert_eq!(logs.len(), 1);
    let body = s.item_overlay(a.id, logs[0].id).await.unwrap().into_iter().find(|b| b.tag == 0x1000_001F).unwrap();
    let units: Vec<u16> = body.value.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let text = String::from_utf16(&units[..units.len() - 1]).unwrap();
    // 3 lines per entry, at most 40 lines kept.
    assert!(text.lines().count() <= 40 && text.matches("ClientInfo").count() >= 10, "{text}");
}
