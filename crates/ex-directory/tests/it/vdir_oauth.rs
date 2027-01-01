//! `Get-`/`Set-` `{Autodiscover,WebServices,Oab,Mapi}VirtualDirectory` (OAuth setting) and `Get-ActiveSyncVirtualDirectory`.

use ex_directory::shell::{Env, run};
use ex_store::Store;

async fn go(store: &Store, env: &Env, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    run(store, env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
    Ok(String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn oauth_setting_round_trips_per_virtual_directory() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "ex1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| p.to_owned()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    for (noun, name, key) in [
        ("Autodiscover", "Autodiscover (Default Web Site)", "autodiscover"),
        ("WebServices", "EWS (Default Web Site)", "ews"),
        ("Oab", "OAB (Default Web Site)", "oab"),
    ] {
        let get = format!("Get-{noun}VirtualDirectory");
        let set = format!("Set-{noun}VirtualDirectory");
        let out = go(&store, &env, &[&get, "--fl", "OAuthAuthentication"]).await.unwrap();
        assert!(out.contains("OAuthAuthentication : True"), "{out}");
        go(&store, &env, &[&set, "-Identity", name, "-OAuthAuthentication", "$false"]).await.unwrap();
        assert!(!store.vdir_oauth_enabled(key).await.unwrap());
        let out = go(&store, &env, &[&get, "--fl", "OAuthAuthentication"]).await.unwrap();
        assert!(out.contains("OAuthAuthentication : False"), "{out}");
        // The other directories are not touched.
        assert!(store.vdir_oauth_enabled("activesync").await.unwrap());
        go(&store, &env, &[&set, "-Identity", &format!("EX1\\{name}"), "-OAuthAuthentication", "$true"]).await.unwrap();
        assert!(store.vdir_oauth_enabled(key).await.unwrap());
        assert!(go(&store, &env, &[&set, "-Identity", "nope", "-OAuthAuthentication", "$true"]).await.unwrap_err().contains("couldn't be found"));
    }
    // MAPI: OAuth is a member of IISAuthenticationMethods (default Ntlm, OAuth, Negotiate).
    let out = go(&store, &env, &["Get-MapiVirtualDirectory", "--fl", "IISAuthenticationMethods"]).await.unwrap();
    assert!(out.contains("Ntlm") && out.contains("OAuth") && out.contains("Negotiate"), "{out}");
    go(&store, &env, &["Set-MapiVirtualDirectory", "-Identity", "mapi (Default Web Site)", "-IISAuthenticationMethods", "ntlm,Negotiate"]).await.unwrap();
    assert!(!store.vdir_oauth_enabled("mapi").await.unwrap());
    let out = go(&store, &env, &["Get-MapiVirtualDirectory", "--fl", "IISAuthenticationMethods"]).await.unwrap();
    assert!(out.contains("Ntlm") && !out.contains("OAuth"), "{out}");
    go(&store, &env, &["Set-MapiVirtualDirectory", "-Identity", "mapi (Default Web Site)", "-IISAuthenticationMethods", "Ntlm,OAuth,Negotiate"]).await.unwrap();
    assert!(store.vdir_oauth_enabled("mapi").await.unwrap());
    assert!(go(&store, &env, &["Set-MapiVirtualDirectory", "-Identity", "mapi (Default Web Site)", "-IISAuthenticationMethods", "Bogus"]).await.is_err());
    // ActiveSync is shown, with no OAuth switch of its own.
    let out = go(&store, &env, &["Get-ActiveSyncVirtualDirectory"]).await.unwrap();
    assert!(out.contains("Microsoft-Server-ActiveSync (Default Web Site)") && out.contains("EX1"), "{out}");
    assert!(go(&store, &env, &["Get-AutodiscoverVirtualDirectory", "-Server", "nope"]).await.unwrap_err().contains("was not found"));
}

#[tokio::test]
async fn activesync_client_cert_auth_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "ex1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| p.to_owned()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let ident = "Microsoft-Server-ActiveSync (Default Web Site)";
    let out = go(&store, &env, &["Get-ActiveSyncVirtualDirectory", "--fl", "ClientCertAuth"]).await.unwrap();
    assert!(out.contains("ClientCertAuth : Ignore"), "{out}");
    go(&store, &env, &["Set-ActiveSyncVirtualDirectory", "-Identity", ident, "-ClientCertAuth", "required"]).await.unwrap();
    let out = go(&store, &env, &["Get-ActiveSyncVirtualDirectory", "--fl", "ClientCertAuth"]).await.unwrap();
    assert!(out.contains("ClientCertAuth : Required"), "{out}");
    assert_eq!(store.vdir_client_cert_auth("activesync").await.unwrap().as_deref(), Some("Required"));
    assert!(go(&store, &env, &["Set-ActiveSyncVirtualDirectory", "-Identity", ident, "-ClientCertAuth", "Bogus"]).await.is_err());
    assert!(go(&store, &env, &["Set-ActiveSyncVirtualDirectory", "-Identity", "nope", "-ClientCertAuth", "Ignore"]).await.unwrap_err().contains("couldn't be found"));
}
