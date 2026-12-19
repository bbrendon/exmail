use ex_auth::{AuthError, Credentials, authenticate, hash_password};
use ex_store::Store;

#[tokio::test]
async fn authenticates_by_any_login_form() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("bob@example.com", "Bob", Some(&hash_password("pw")))
        .await
        .unwrap();
    s.add_address(a.id, "robert@example.com").await.unwrap();
    s.create_account("nopw@example.com", "No Password", None)
        .await
        .unwrap();

    let c = |u: &str, p: &str| Credentials {
        username: u.into(),
        password: p.into(),
    };
    for login in [
        "bob@example.com",
        "BOB@example.com",
        "robert@example.com",
        "CONSOTO\\bob",
        "bob",
    ] {
        let acct = authenticate(&s, &c(login, "pw"), Some("example.com"))
            .await
            .unwrap();
        assert_eq!(acct.id, a.id, "{login}");
    }
    for (u, p) in [
        ("bob@example.com", "wrong"),
        ("nobody@example.com", "pw"),
        ("nopw@example.com", ""),
    ] {
        assert!(
            matches!(
                authenticate(&s, &c(u, p), None).await,
                Err(AuthError::BadCredentials)
            ),
            "{u}"
        );
    }
}

#[tokio::test]
async fn cached_logins_follow_password_changes_and_never_cache_failures() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s
        .create_account("carol@example.com", "Carol", Some(&hash_password("old")))
        .await
        .unwrap();
    let c = |p: &str| Credentials {
        username: "carol@example.com".into(),
        password: p.into(),
    };
    authenticate(&s, &c("old"), None).await.unwrap();
    // Cached now: still correct for right and wrong passwords.
    authenticate(&s, &c("old"), None).await.unwrap();
    assert!(authenticate(&s, &c("other"), None).await.is_err());
    // A password change (as the CLI does it, straight in the store) takes effect at once.
    s.set_password_hash(a.id, &hash_password("new"))
        .await
        .unwrap();
    assert!(
        authenticate(&s, &c("old"), None).await.is_err(),
        "old password no longer accepted"
    );
    authenticate(&s, &c("new"), None).await.unwrap();
    // (That the cache is really used is checked deterministically by `local_cache_is_bound_to_the_stored_hash_and_the_password`
    // in src/lib.rs: a timing bound here broke when a sibling test, whose account is also id 1 in this process's
    // global cache, evicted the entry.)
}

#[tokio::test]
async fn shared_room_and_equipment_mailboxes_cannot_log_in_even_with_a_password() {
    use ex_store::AccountKind;
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let c = |u: &str| Credentials {
        username: u.into(),
        password: "pw".into(),
    };
    let hash = hash_password("pw");
    // A user mailbox converted to shared/room/equipment keeps its stored password hash: the
    // login must still be refused, including one that is already in the login cache.
    for (addr, kind) in [
        ("help@example.com", AccountKind::Shared),
        ("room1@example.com", AccountKind::Room),
        ("beamer@example.com", AccountKind::Equipment),
    ] {
        let a = s.create_account(addr, addr, Some(&hash)).await.unwrap();
        authenticate(&s, &c(addr), None).await.unwrap();
        s.set_account_kind(a.id, kind).await.unwrap();
        assert!(
            matches!(
                authenticate(&s, &c(addr), None).await,
                Err(AuthError::BadCredentials)
            ),
            "{addr}"
        );
    }
}

#[tokio::test]
async fn nt_hash_follows_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    // Created with an Argon2 hash only (as before NTLM existed): no NT hash, NTLM refused.
    let a = s
        .create_account("dave@example.com", "Dave", Some(&hash_password("one")))
        .await
        .unwrap();
    assert_eq!(s.nt_hash(a.id).await.unwrap(), None);
    assert!(matches!(
        ex_auth::ntlm_credentials(&s, "dave", "EXAMPLE", Some("example.com")).await,
        Err(AuthError::BadCredentials)
    ));
    // A failed login backfills nothing; a good one does, and the stored value is MS-NLMP's NTOWFv1.
    let c = |p: &str| Credentials {
        username: "dave@example.com".into(),
        password: p.into(),
    };
    assert!(authenticate(&s, &c("nope"), None).await.is_err());
    assert_eq!(s.nt_hash(a.id).await.unwrap(), None);
    authenticate(&s, &c("one"), None).await.unwrap();
    assert_eq!(
        s.nt_hash(a.id).await.unwrap(),
        Some(ex_auth::nt_hash("one"))
    );
    let (acct, h) = ex_auth::ntlm_credentials(&s, "dave", "EXAMPLE", Some("example.com"))
        .await
        .unwrap();
    assert_eq!((acct.id, h), (a.id, ex_auth::nt_hash("one")));
    // Setting the password replaces both hashes; the Argon2-only setter forgets the NT hash.
    ex_auth::set_password(&s, a.id, "two").await.unwrap();
    assert_eq!(
        s.nt_hash(a.id).await.unwrap(),
        Some(ex_auth::nt_hash("two"))
    );
    authenticate(&s, &c("two"), None).await.unwrap();
    s.set_password_hash(a.id, &hash_password("three"))
        .await
        .unwrap();
    assert_eq!(s.nt_hash(a.id).await.unwrap(), None);
    // A password login of the old password does not resurrect its NT hash.
    assert!(authenticate(&s, &c("two"), None).await.is_err());
    assert_eq!(s.nt_hash(a.id).await.unwrap(), None);
    // A mailbox set to LDAP authentication is never served locally.
    ex_auth::set_password(&s, a.id, "four").await.unwrap();
    let ldap = ex_auth::AuthSetting {
        source: ex_core::config::AuthSource::Ldap,
        ldap_login: None,
    };
    ex_auth::set_auth_setting(&s, a.id, &ldap).await.unwrap();
    assert!(matches!(
        ex_auth::ntlm_credentials(&s, "dave@example.com", "", None).await,
        Err(AuthError::BadCredentials)
    ));
}
