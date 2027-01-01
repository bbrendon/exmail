//! `Get-OwaVirtualDirectory` / `Set-OwaVirtualDirectory`: the authentication flags and Exchange's validation.

use ex_directory::shell::{Env, run};
use ex_store::Store;

async fn go(store: &Store, env: &Env, line: &str) -> Result<(String, String), String> {
    let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    run(store, env, &args, &mut out, &mut err)
        .await
        .map_err(|e| e.0)?;
    Ok((
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    ))
}

#[tokio::test]
async fn owa_virtual_directory_authentication_flags() {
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
    let (out, _) = go(&store, &env, "Get-OwaVirtualDirectory").await.unwrap();
    assert!(
        out.contains("Name")
            && out.contains("Server")
            && out.contains("OwaVersion")
            && out.contains("owa (Default Web Site)")
            && out.contains("EX1"),
        "{out}"
    );
    let (out, _) = go(
        &store,
        &env,
        "Get-OwaVirtualDirectory --fl AdfsAuthentication,FormsAuthentication,OAuthAuthentication",
    )
    .await
    .unwrap();
    assert!(
        out.contains("AdfsAuthentication  : False") && out.contains("FormsAuthentication : True"),
        "{out}"
    );
    assert!(
        go(&store, &env, "Get-OwaVirtualDirectory -Server nope")
            .await
            .unwrap_err()
            .contains("was not found")
    );
    // ADFS on and OAuth on are exclusive, in both orders and in one call.
    let args = |extra: &[&str]| -> Vec<String> {
        [
            "Set-OwaVirtualDirectory",
            "-Identity",
            "owa (Default Web Site)",
        ]
        .iter()
        .chain(extra)
        .map(|s| (*s).to_owned())
        .collect()
    };
    let set = |extra: &[&str]| {
        let a = args(extra);
        let (store, env) = (&store, &env);
        async move {
            let (mut o, mut e) = (Vec::new(), Vec::new());
            run(store, env, &a, &mut o, &mut e)
                .await
                .map(|()| String::from_utf8(e).unwrap())
                .map_err(|x| x.0)
        }
    };
    let both = "You can't enable both OAuth and ADFS authentication together. Re-run command to ensure only one of them is being enabled.";
    assert_eq!(
        set(&[
            "-AdfsAuthentication",
            "$true",
            "-OAuthAuthentication",
            "$true"
        ])
        .await
        .unwrap_err(),
        both
    );
    set(&["-AdfsAuthentication", "$true"]).await.unwrap();
    assert_eq!(
        set(&["-OAuthAuthentication", "$true"]).await.unwrap_err(),
        both
    );
    let a = store.owa_vdir_auth().await.unwrap();
    assert_eq!((a.adfs, a.oauth), (Some(true), None));
    // Windows authentication turns forms off; turning every method off warns.
    set(&["-WindowsAuthentication", "$true"]).await.unwrap();
    assert_eq!(store.owa_vdir_auth().await.unwrap().forms, Some(false));
    let w = set(&[
        "-AdfsAuthentication",
        "$false",
        "-BasicAuthentication",
        "$false",
        "-WindowsAuthentication",
        "$false",
    ])
    .await
    .unwrap();
    assert!(w.contains("No form of authentication has been specified for the 'EX1\\owa (Default Web Site)' virtual directory. Use the Set-OwaVirtualDirectory cmdlet to specify the authentication method."), "{w}");
    assert!(
        go(&store, &env, "Get-OwaVirtualDirectory -Identity nothing")
            .await
            .unwrap_err()
            .contains("couldn't be found")
    );
}
