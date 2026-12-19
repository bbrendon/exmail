//! Signed and encrypted messages: the one attachment `smime.p7m`, and changes that leave the signed bytes alone.
//! Lab: tests/live/smime_probe.py, smime_edit_probe.py; analysis/live/smime.txt, smime-edit.txt.

use crate::tests::{Env, call_as, codes, env, first};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Flags, FolderRole, Item};

const A: &str = "alice@example.test";
const PART: &str = "--sig1\r\nContent-Type: text/plain; charset=us-ascii\r\nX-Odd:   kept\r\n\r\nsigned  words \r\nline two\r\n--sig1\r\nContent-Type: application/x-pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\n\r\nAAEC\r\n--sig1--\r\n";
const TYPE: &str = "Content-Type: multipart/signed; protocol=\"application/x-pkcs7-signature\"; micalg=SHA1; boundary=\"sig1\"";
const OPAQUE: &str = "Content-Type: application/pkcs7-mime; smime-type=enveloped-data; name=\"smime.p7m\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAECAw==\r\n";

async fn put(e: &Env, content: &str) -> String {
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let raw = format!("From: bob@example.test\r\nTo: {A}\r\nSubject: s\r\nMessage-ID: <m@t>\r\nMIME-Version: 1.0\r\n{content}");
    let item = st.append_message(a.id, inbox, raw.as_bytes(), Flags::SEEN, &[], None).await.unwrap();
    crate::EwsIds::new(&a).item(item.id)
}

async fn stored(e: &Env, id: &str) -> (Item, String) {
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let item = st.item(a.id, crate::ids::decode_item(id).unwrap().id).await.unwrap();
    let raw = st.item_content(&item).await.unwrap();
    (item, String::from_utf8(raw.to_vec()).unwrap())
}

/// (name, type, content) of the attachments and the text body; each id GetItem lists is opened with GetAttachment.
async fn view(e: &Env, id: &str) -> (Vec<(String, String, Vec<u8>)>, String) {
    let (_, t, d) = call_as(e, A, &format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType><t:AdditionalProperties><t:FieldURI FieldURI="item:Attachments"/><t:FieldURI FieldURI="item:Body"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{t}");
    let m = first(&d, "Message");
    let mut out = Vec::new();
    for a in m.t("Attachments").map(|a| a.children.clone()).unwrap_or_default() {
        let aid = first(&a, "AttachmentId").attr("Id").unwrap().to_owned();
        let (_, t, d) = call_as(e, A, &format!(r#"<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{aid}"/></m:AttachmentIds></m:GetAttachment>"#)).await;
        let f = first(&d, "FileAttachment");
        assert_eq!(f.t_text("Name"), a.t_text("Name"), "{t}");
        out.push((f.t_text("Name").unwrap().to_owned(), f.t_text("ContentType").unwrap().to_owned(), B64.decode(f.t_text("Content").unwrap()).unwrap()));
    }
    (out, m.t_text("Body").unwrap_or_default().to_owned())
}

async fn update(e: &Env, id: &str, field: &str, value: &str) {
    let (_, t, d) = call_as(e, A, &format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:{field}"/><t:Message>{value}</t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{t}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_message_lists_and_keeps_its_signed_part() {
    let e = env().await;
    let id = put(&e, &format!("{TYPE}\r\n\r\npreamble\r\n{PART}")).await;
    let want = vec![("smime.p7m".to_owned(), "multipart/signed".to_owned(), format!("{TYPE}\r\n\r\n{PART}").into_bytes())];
    let (atts, body) = view(&e, &id).await;
    assert_eq!(atts, want);
    assert!(body.contains("signed  words"), "{body}");
    update(&e, &id, "Subject", "<t:Subject>changed</t:Subject>").await;
    update(&e, &id, "Body", r#"<t:Body BodyType="Text">new body</t:Body>"#).await;
    let (item, raw) = stored(&e, &id).await;
    assert_eq!((item.item_class.as_str(), item.subject.as_str()), ("IPM.Note.SMIME.MultipartSigned", "changed"));
    assert!(raw.contains("Subject: changed\r\n") && raw.ends_with(&format!("\r\n\r\n{PART}")), "{raw}");
    assert_eq!(raw.to_ascii_lowercase().matches("mime-version:").count(), 1, "{raw}");
    assert_eq!(view(&e, &id).await.0, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_encrypted_message_keeps_its_content_and_type() {
    let e = env().await;
    let id = put(&e, OPAQUE).await;
    let want = vec![("smime.p7m".to_owned(), "application/pkcs7-mime".to_owned(), vec![0, 1, 2, 3])];
    assert_eq!(view(&e, &id).await, (want.clone(), String::new()));
    update(&e, &id, "Subject", "<t:Subject>changed</t:Subject>").await;
    let (item, raw) = stored(&e, &id).await;
    assert_eq!(item.item_class, "IPM.Note.SMIME");
    assert!(raw.contains("smime-type=enveloped-data") && raw.contains("AAECAw=="), "{raw}");
    assert_eq!(view(&e, &id).await.0, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_added_file_stands_next_to_the_signed_part_and_can_go_again() {
    let e = env().await;
    let id = put(&e, &format!("{TYPE}\r\n\r\n{PART}")).await;
    let (_, t, d) = call_as(&e, A, &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{id}"/><m:Attachments><t:FileAttachment><t:Name>added.txt</t:Name><t:Content>aGk=</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{t}");
    let added = first(&d, "AttachmentId").attr("Id").unwrap().to_owned();
    let (atts, body) = view(&e, &id).await;
    assert_eq!(atts.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["smime.p7m", "added.txt"]);
    assert_eq!(atts[0].2, format!("{TYPE}\r\n\r\n{PART}").into_bytes());
    assert!(body.contains("signed  words"), "{body}");
    assert_eq!(stored(&e, &id).await.0.item_class, "IPM.Note.SMIME.MultipartSigned");
    let (_, t, d) = call_as(&e, A, &format!(r#"<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{added}"/></m:AttachmentIds></m:DeleteAttachment>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{t}");
    assert!(stored(&e, &id).await.1.ends_with(&format!("\r\n\r\n{PART}")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_made_with_the_class_and_smime_p7m_is_signed_content() {
    let e = env().await;
    let content = B64.encode(format!("{TYPE}\r\n\r\n{PART}"));
    let (_, t, d) = call_as(&e, A, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:ItemClass>IPM.Note.SMIME.MultipartSigned</t:ItemClass><t:Subject>s</t:Subject><t:Attachments><t:FileAttachment><t:Name>smime.p7m</t:Name><t:ContentType>multipart/signed</t:ContentType><t:Content>{content}</t:Content></t:FileAttachment></t:Attachments></t:Message></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{t}");
    let id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let (item, raw) = stored(&e, &id).await;
    assert_eq!(item.item_class, "IPM.Note.SMIME.MultipartSigned");
    assert!(raw.ends_with(&format!("\r\n\r\n{PART}")), "{raw}");
}

const INNER: &str = "--sig1\r\nContent-Type: multipart/mixed; boundary=\"in1\"\r\n\r\n--in1\r\nContent-Type: text/plain\r\n\r\nwith a file\r\n--in1\r\nContent-Type: text/plain; name=\"inner.txt\"\r\nContent-Disposition: attachment; filename=\"inner.txt\"\r\n\r\ninner\r\n--in1--\r\n--sig1\r\nContent-Type: application/x-pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\n\r\nAAEC\r\n--sig1--\r\n";

async fn owa(e: &Env, control: bool, body: &str) -> String {
    let a = e.state.store.account_by_address(A).await.unwrap().unwrap();
    let body = body.replacen(' ', r#" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" "#, 1);
    crate::with_smime_control(control, crate::run_operation(e.state.clone(), a, "Exchange2016", body.as_bytes())).await.map_err(|f| f.message).unwrap()
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Vec<&'a str> {
    s.split(a).skip(1).map(|p| p.split(b).next().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outlook_on_the_web_opens_the_signed_content() {
    let e = env().await;
    let id = put(&e, &format!("{TYPE}\r\n\r\n{INNER}")).await;
    let before = stored(&e, &id).await.1;
    let get = format!(r#"<m:GetItem xmlns:z="z"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Attachments"/><t:FieldURI FieldURI="item:HasAttachments"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    for (control, name, content) in [(false, "inner.txt", b"inner".to_vec()), (true, "smime.p7m", format!("{TYPE}\r\n\r\n{INNER}").into_bytes())] {
        let x = owa(&e, control, &get).await;
        assert_eq!(between(&x, "<t:Name>", "<"), [name], "{x}");
        let aid = between(&x, "<t:AttachmentId Id=\"", "\"")[0].to_owned();
        let x = owa(&e, control, &format!(r#"<m:GetAttachment xmlns:z="z"><m:AttachmentIds><t:AttachmentId Id="{aid}"/></m:AttachmentIds></m:GetAttachment>"#)).await;
        assert_eq!(B64.decode(between(&x, "<t:Content>", "<")[0]).unwrap(), content, "{x}");
        if !control {
            owa(&e, false, &format!(r#"<m:DeleteAttachment xmlns:z="z"><m:AttachmentIds><t:AttachmentId Id="{aid}"/></m:AttachmentIds></m:DeleteAttachment>"#)).await;
            assert_eq!(stored(&e, &id).await.1, before, "the stored message is not touched");
        }
    }
    // Lab: a signed message without files has no attachments, unless only the stored flag is asked for.
    let id = put(&e, &format!("{TYPE}\r\n\r\n{PART}")).await;
    let x = owa(&e, false, &get.replace(&between(&get, "ItemId Id=\"", "\"")[0].to_owned(), &id)).await;
    assert!(between(&x, "<t:Name>", "<").is_empty() && x.contains("<t:HasAttachments>false<"), "{x}");
    let x = owa(&e, true, &get.replace(&between(&get, "ItemId Id=\"", "\"")[0].to_owned(), &id)).await;
    assert!(x.contains("<t:HasAttachments>true<"), "{x}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forward_carries_the_signed_content_or_the_encrypted_file() {
    let e = env().await;
    for (content, file, words, class) in [(format!("{TYPE}\r\n\r\n{INNER}"), "inner.txt", "with a file", "IPM.Note"), (OPAQUE.to_owned(), "smime.p7m", "", "IPM.Note")] {
        let id = put(&e, &content).await;
        let (_, t, d) = call_as(&e, A, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:ForwardItem><t:ReferenceItemId Id="{id}"/><t:NewBodyContent BodyType="Text">see</t:NewBodyContent></t:ForwardItem></m:Items></m:CreateItem>"#)).await;
        assert_eq!(codes(&d), vec!["NoError"], "{t}");
        let new = first(&d, "ItemId").attr("Id").unwrap().to_owned();
        let (atts, body) = view(&e, &new).await;
        assert_eq!(atts.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), [file], "{}", stored(&e, &new).await.1);
        assert!(body.contains("see") && body.contains(words), "{body}");
        assert_eq!(stored(&e, &new).await.0.item_class, class);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_never_turns_an_ordinary_file_into_the_message() {
    let e = env().await;
    // What a change by an older build left: the class, a text and the signature as a file.
    let id = put(&e, &format!("{TYPE}\r\n\r\n{PART}")).await;
    let item = stored(&e, &id).await.0;
    let raw = "Subject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nthe words\r\n--m\r\nContent-Type: application/x-pkcs7-signature; name=\"smime.p7s\"\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\n\r\nsig\r\n--m--\r\n";
    e.state.store.replace_message_content(item.account_id, item.id, raw.as_bytes()).await.unwrap();
    assert_eq!(stored(&e, &id).await.0.item_class, "IPM.Note.SMIME.MultipartSigned");
    update(&e, &id, "Subject", "<t:Subject>changed</t:Subject>").await;
    let (atts, body) = view(&e, &id).await;
    assert!(body.contains("the words"), "{body}");
    assert_eq!(atts.iter().map(|a| (a.0.as_str(), a.2.as_slice())).collect::<Vec<_>>(), [("smime.p7s", &b"sig"[..])]);
}
