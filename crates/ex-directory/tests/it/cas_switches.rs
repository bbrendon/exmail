//! `Set-CASMailbox` of the protocol switches and what `Get-CASMailbox` shows of them.

use ex_directory::casmailbox::{self, EwsAccessPolicy, Switches};
use ex_directory::shell::{Env, run};
use ex_store::Store;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
    ann: i64,
}

async fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let env = Env {
        hostname: "dc1.contoso.com".into(),
        domains: vec!["contoso.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: dir.path().to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let ann = store.create_account("ann@contoso.com", "Ann", None).await.unwrap().id;
    Lab { _dir: dir, store, env, ann }
}

impl Lab {
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err).await.map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    async fn set(&self, args: &[&str]) -> Result<String, String> {
        let mut all = vec!["Set-CASMailbox", "Ann"];
        all.extend_from_slice(args);
        self.run(&all).await
    }
    async fn switches(&self) -> Switches {
        casmailbox::load(&self.store, self.ann).await.unwrap()
    }
}

fn line<'a>(out: &'a str, name: &str) -> &'a str {
    let l = out.lines().find(|l| l.split(':').next().is_some_and(|k| k.trim() == name)).unwrap_or_else(|| panic!("{name}: {out}"));
    l.split_once(':').unwrap().1.trim()
}

#[tokio::test]
async fn the_switches_are_set_shown_and_taken_back() {
    let l = lab().await;
    l.set(&["-ActiveSyncEnabled", "$false", "-OWAEnabled", "$false", "-OWAforDevicesEnabled", "$false", "-ECPEnabled", "$false", "-MAPIEnabled", "$false", "-EwsEnabled", "$false"]).await.unwrap();
    let out = l.run(&["Get-CASMailbox", "Ann", "--fl"]).await.unwrap();
    for name in ["ActiveSyncEnabled", "OWAEnabled", "OWAforDevicesEnabled", "ECPEnabled", "MAPIEnabled", "EwsEnabled"] {
        assert_eq!(line(&out, name), "False", "{name}");
    }
    l.set(&["-ActiveSyncEnabled", "$true", "-OWAEnabled", "$true", "-OWAforDevicesEnabled", "$true", "-ECPEnabled", "$true", "-MAPIEnabled", "$true", "-EwsEnabled", "$null"]).await.unwrap();
    assert_eq!(l.switches().await, Switches::default());
    assert!(l.store.get_config(l.ann, "casmailbox.client").await.unwrap().is_none());
}

#[tokio::test]
async fn the_ews_lists_set_the_policy() {
    let l = lab().await;
    l.set(&["-EwsAllowList", "Foo*,*Bar"]).await.unwrap();
    let s = l.switches().await;
    assert_eq!(s.ews_access_policy, Some(EwsAccessPolicy::EnforceAllowList));
    assert_eq!(s.ews_exceptions, ["Foo*", "*Bar"]);
    l.set(&["-EwsBlockList", "Baz"]).await.unwrap();
    let s = l.switches().await;
    assert_eq!((s.ews_access_policy, s.ews_exceptions), (Some(EwsAccessPolicy::EnforceBlockList), vec!["Baz".to_owned()]));
    let e = l.set(&["-EwsAllowList", "a", "-EwsBlockList", "b"]).await.unwrap_err();
    assert_eq!(e, "The EwsAllowList and EwsBlockList parameters can't both be specified.");
    assert!(l.set(&["-EwsApplicationAccessPolicy", "EnforceAllowList", "-EwsBlockList", "b"]).await.is_err());
    assert!(l.set(&["-EwsApplicationAccessPolicy", "EnforceBlockList", "-EwsAllowList", "b"]).await.is_err());
    // the policy alone empties the list
    l.set(&["-EwsApplicationAccessPolicy", "EnforceAllowList"]).await.unwrap();
    let s = l.switches().await;
    assert_eq!((s.ews_access_policy, s.ews_exceptions.len()), (Some(EwsAccessPolicy::EnforceAllowList), 0));
}
