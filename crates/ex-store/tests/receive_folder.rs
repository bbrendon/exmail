//! The receive-folder table: defaults, longest-prefix lookup, set and remove.

use ex_store::{FolderRole, Store};

#[tokio::test]
async fn defaults_lookup_set_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
    let root = s.folder_by_role(a.id, FolderRole::Root).await.unwrap().id;

    // A new mailbox: "" / IPC / IPM / REPORT.IPM, in binary class order.
    let t: Vec<_> = s
        .receive_folders(a.id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.message_class, e.folder_id))
        .collect();
    assert_eq!(
        t,
        vec![
            (String::new(), inbox),
            ("IPC".into(), root),
            ("IPM".into(), inbox),
            ("REPORT.IPM".into(), inbox)
        ]
    );

    // Longest prefix at a dot boundary, case-insensitive; an unknown class falls to "".
    let get = |c: &'static str| {
        let s = s.clone();
        async move {
            s.receive_folder(a.id, c)
                .await
                .unwrap()
                .map(|e| (e.message_class, e.folder_id))
        }
    };
    assert_eq!(get("ipm.note").await, Some(("IPM".into(), inbox)));
    assert_eq!(get("IPC.Foo").await, Some(("IPC".into(), root)));
    assert_eq!(get("IPMX").await, Some((String::new(), inbox)));
    assert_eq!(
        get("Report.IPM.Note.NDR").await,
        Some(("REPORT.IPM".into(), inbox))
    );

    let f = s
        .create_folder(
            a.id,
            s.folder_by_role(a.id, FolderRole::MsgFolderRoot)
                .await
                .unwrap()
                .id,
            "Appts",
            "IPF.Appointment",
        )
        .await
        .unwrap();
    s.set_receive_folder(a.id, "ipm.appointment", Some(f.id))
        .await
        .unwrap();
    assert_eq!(
        get("IPM.Appointment.Foo").await,
        Some(("IPM.APPOINTMENT".into(), f.id))
    );
    assert_eq!(get("IPM.Note").await, Some(("IPM".into(), inbox)));
    assert!(s.is_receive_folder(a.id, f.id).await.unwrap());
    // Setting the same folder again changes nothing; a folder that does not exist is NotFound.
    s.set_receive_folder(a.id, "IPM.Appointment", Some(f.id))
        .await
        .unwrap();
    assert!(matches!(
        s.set_receive_folder(a.id, "IPM.Task", Some(987_654)).await,
        Err(ex_store::Error::NotFound)
    ));
    // Removing a class with no row is not an error; removing a real one falls back to the shorter prefix.
    s.set_receive_folder(a.id, "IPM.Nothing", None)
        .await
        .unwrap();
    s.set_receive_folder(a.id, "IPM.Appointment", None)
        .await
        .unwrap();
    assert_eq!(get("IPM.Appointment").await, Some(("IPM".into(), inbox)));
    assert!(!s.is_receive_folder(a.id, f.id).await.unwrap());
    assert_eq!(s.receive_folders(a.id).await.unwrap().len(), 4);
}
