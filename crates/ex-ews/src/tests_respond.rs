//! What `ReplyToItem`, `ReplyAllToItem` and `ForwardItem` make of a message with a layout, a picture and a file
//! (lab: tests/live/reply_forward_probe.py).

use crate::mime::{MimeDoc, parse_doc};
use crate::tests::{Env, call_as, codes, env, first};
use ex_store::{Flags, FolderRole};

const A: &str = "alice@example.test";

const ORIGINAL: &str = "From: \"Rene Ext\" <rene@remote.test>\r\nTo: alice@example.test, Dora <dora@remote.test>\r\nCc: Carol <carol@remote.test>\r\nSubject: Re: RE: Rich\r\n\
    Date: Tue, 15 Dec 2026 10:05:06 +0000\r\nImportance: high\r\nMessage-ID: <2@remote.test>\r\nReferences: <1@remote.test>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n\
    --m\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: text/html; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n\
    <html><head><style>p{color:red}</style></head><body bgcolor=3D\"#ffffee\"><p>caf=E9</p><img src=3D\"cid:logo@x\"><script>x()</script></body></html>\r\n--r\r\n\
    Content-Type: image/png; name=logo.png\r\nContent-ID: <logo@x>\r\nContent-Disposition: inline; filename=logo.png\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw==\r\n--r--\r\n--m\r\n\
    Content-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n--m--\r\n";

async fn original(e: &Env, raw: &str) -> String {
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    st.append_message(a.id, inbox, raw.as_bytes(), Flags::SEEN, &[], None).await.unwrap();
    let (_, text, d) = call_as(e, A, r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    first(&d, "ItemId").attr("Id").unwrap().to_owned()
}

/// The only message of Drafts (or Sent Items), parsed and raw.
async fn only(e: &Env, role: FolderRole) -> (MimeDoc, String) {
    let st = &e.state.store;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let f = st.folder_by_role(a.id, role).await.unwrap().id;
    let items = st.items(a.id, f).await.unwrap();
    assert_eq!(items.len(), 1);
    let raw = st.item_content(&items[0]).await.unwrap();
    (parse_doc(&raw, true), String::from_utf8_lossy(&raw).into_owned())
}

/// Makes the answer as a draft and takes it out again.
async fn draft(e: &Env, kind: &str, attrs: &str, inner: &str, id: &str) -> (MimeDoc, String) {
    let st = &e.state.store;
    let (_, text, d) = call_as(e, A, &format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:{kind}{attrs}><t:ReferenceItemId Id="{id}"/>{inner}</t:{kind}></m:Items></m:CreateItem>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let out = only(e, FolderRole::Drafts).await;
    let a = st.account_by_address(A).await.unwrap().unwrap();
    let f = st.folder_by_role(a.id, FolderRole::Drafts).await.unwrap().id;
    for i in st.items(a.id, f).await.unwrap() {
        st.purge_item(a.id, i.id).await.unwrap();
    }
    out
}

const HTML: &str = r#"<t:NewBodyContent BodyType="HTML">&lt;html&gt;&lt;head&gt;&lt;style&gt;b{color:blue}&lt;/style&gt;&lt;/head&gt;&lt;body&gt;&lt;b&gt;Mine&lt;/b&gt;&lt;/body&gt;&lt;/html&gt;</t:NewBodyContent>"#;
const TEXT: &str = r#"<t:NewBodyContent BodyType="Text">Mine</t:NewBodyContent>"#;

fn attached(d: &MimeDoc) -> Vec<(&str, bool)> {
    d.attachments.iter().map(|a| (a.name.as_str(), a.inline)).collect()
}

fn people(l: &[crate::mime::Person]) -> Vec<&str> {
    l.iter().map(|p| p.email.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_keep_the_layout_and_the_pictures_of_the_original() {
    let e = env().await;
    let id = original(&e, ORIGINAL).await;

    let (d, raw) = draft(&e, "ReplyAllToItem", "", HTML, &id).await;
    let html = d.html.clone().unwrap();
    assert!(html.contains("<body bgcolor=\"#ffffee\">") && html.contains("p{color:red}") && html.contains("cid:logo@x") && !html.contains("x()"), "{html}");
    let order: Vec<usize> = ["b{color:blue}", "<b>Mine</b>", "id=\"divRplyFwdMsg\"", "<p>caf\u{e9}</p>"].iter().map(|s| html.find(s).unwrap_or_else(|| panic!("{s}: {html}"))).collect();
    assert!(order.is_sorted(), "{html}");
    assert_eq!(attached(&d), [("logo.png", true)]);
    assert_eq!((people(&d.to), people(&d.cc)), (vec!["rene@remote.test", "dora@remote.test"], vec!["carol@remote.test"]));
    assert_eq!((d.subject.as_str(), d.importance.as_deref()), ("RE: RE: Rich", None));
    assert!(raw.contains("In-Reply-To: <2@remote.test>\r\n") && raw.contains("References: <1@remote.test>,<2@remote.test>\r\n") && raw.contains("Thread-Topic: RE: Rich\r\n"), "{raw}");
    let text = d.text.unwrap();
    let lines = "________________________________\r\nFrom: Rene Ext <rene@remote.test>\r\nSent: Tuesday, December 15, 2026 10:05:06 AM\r\nTo: Alice; Dora\r\nCc: Carol\r\nSubject: Re: RE: Rich\r\n\r\n";
    assert!(text.to_lowercase().starts_with(&format!("mine\r\n{lines}").to_lowercase()) && text.contains("caf\u{e9}"), "{text}");

    let (d, _) = draft(&e, "ForwardItem", r#" SubjectPrefix="Fw: " TimeFormat="HH:mm""#, HTML, &id).await;
    assert_eq!(attached(&d), [("logo.png", true), ("a.pdf", false)]);
    assert_eq!((d.subject.as_str(), d.importance.as_deref()), ("Fw: RE: Rich", Some("High")));
    assert!(d.html.unwrap().contains("<b>Sent:</b> Tuesday, December 15, 2026 10:05<br>"));

    // Lab: a plain answer is plain text; the picture is an ordinary attachment.
    let (d, _) = draft(&e, "ReplyToItem", "", TEXT, &id).await;
    assert_eq!((d.html.is_none(), attached(&d)), (true, vec![("logo.png", false)]));
    assert!(d.text.as_deref().unwrap().to_lowercase().starts_with(&format!("mine\r\n________{lines}").to_lowercase()), "{:?}", d.text);
    assert_eq!((people(&d.to), d.cc.len()), (vec!["rene@remote.test"], 0));

    // Without new text the answer has the format of the original; `Body` replaces everything; the block can be left out.
    let (d, _) = draft(&e, "ReplyToItem", "", "", &id).await;
    assert!(d.html.unwrap().contains("<p>caf\u{e9}</p>"));
    let (d, _) = draft(&e, "ReplyToItem", "", r#"<t:Body BodyType="HTML">&lt;i&gt;all&lt;/i&gt;</t:Body>"#, &id).await;
    let html = d.html.unwrap();
    assert!(html.contains("<i>all</i>") && !html.contains("caf") && !html.contains("divRplyFwdMsg"), "{html}");
    let (d, _) = draft(&e, "ReplyToItem", r#" ShouldSkipForwardReplyHeader="true""#, HTML, &id).await;
    assert!(!d.html.unwrap().contains("divRplyFwdMsg"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_html_answer_to_a_plain_message_shows_its_lines() {
    let e = env().await;
    let id = original(&e, "From: rene@remote.test\r\nTo: alice@example.test\r\nSubject: Plain\r\nContent-Type: text/plain; charset=utf-8\r\n\r\none <1>\r\n  two\r\n").await;
    let (d, _) = draft(&e, "ReplyToItem", "", HTML, &id).await;
    let html = d.html.unwrap();
    assert!(html.contains("<b>Mine</b>") && html.contains("<div class=\"PlainText\">one &lt;1&gt;<br>\r\n&nbsp; two"), "{html}");
    let text = d.text.unwrap();
    assert!(text.starts_with("Mine\r\n____") && text.contains("one <1>\r\n  two"), "{text}");
}

/// The way of OWA's editor: a draft, a file attached to it, a changed body, then it is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_answer_keeps_its_pictures_and_added_files_until_it_is_sent() {
    let e = env().await;
    let id = original(&e, ORIGINAL).await;
    let created = |update: &str| format!(r#"<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:ReplyToItem{update}><t:ReferenceItemId Id="{id}"/>{HTML}</t:ReplyToItem></m:Items></m:CreateItem>"#);
    let (_, text, d) = call_as(&e, A, &created("")).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let draft_id = first(&d, "ItemId").attr("Id").unwrap().to_owned();
    let (_, text, d) = call_as(&e, A, &format!(r#"<m:CreateAttachment><m:ParentItemId Id="{draft_id}"/><m:Attachments><t:FileAttachment><t:Name>mine.txt</t:Name><t:Content>aGk=</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>"#)).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let both = |d: &MimeDoc| {
        let mut l: Vec<(String, bool)> = d.attachments.iter().map(|a| (a.name.clone(), a.inline)).collect();
        l.sort();
        assert_eq!(l, [("logo.png".to_owned(), true), ("mine.txt".to_owned(), false)]);
        assert!(d.attachments.iter().any(|a| a.content_id.as_deref() == Some("logo@x")));
    };
    both(&only(&e, FolderRole::Drafts).await.0);
    let (_, text, d) = call_as(&e, A, &created(&format!(" UpdateResponseItemId=\"{draft_id}\""))).await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    both(&only(&e, FolderRole::Drafts).await.0);
    let item = first(&d, "ItemId");
    let (_, text, d) = call_as(
        &e,
        A,
        &format!(
            r#"<m:UpdateItem MessageDisposition="SendAndSaveCopy" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{}" ChangeKey="{}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Body"/><t:Message><t:Body BodyType="HTML">&lt;p&gt;edited&lt;/p&gt;&lt;img src="cid:logo@x"&gt;</t:Body></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#,
            item.attr("Id").unwrap(),
            item.attr("ChangeKey").unwrap_or("x")
        ),
    )
    .await;
    assert_eq!(codes(&d), vec!["NoError"], "{text}");
    let (sent, raw) = only(&e, FolderRole::SentItems).await;
    both(&sent);
    assert!(sent.html.unwrap().contains("<p>edited</p>"), "{raw}");
    assert!(raw.contains("<1@remote.test>") && raw.contains("<2@remote.test>"), "{raw}");
}
