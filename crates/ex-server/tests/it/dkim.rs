//! The DKIM cmdlets as an administrator runs them, with the log at its most talkative: a private key is in the store and
//! nowhere else.

use base64::{Engine, engine::general_purpose::STANDARD};
use ex_store::{Store, dkim::Selector};
use std::{path::Path, process::Command};

/// Standard output and error together.
fn run(config: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_exmail")).arg("-c").arg(config).args(args).env("RUST_LOG", "trace").output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_key_is_in_no_output_and_no_log() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("exmail.toml");
    let data = dir.path().join("data");
    // Nobody answers on that port: a DNS that is down.
    let text = format!("hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {data:?}\n[dns]\nexternal_dns_adapter_enabled = false\nexternal_dns_servers = [\"127.0.0.1:9\"]\n");
    std::fs::write(&config, text).unwrap();
    let (ok, new) = run(&config, &["New-DkimSigningConfig", "example.com", "$true"]);
    assert!(ok && new.contains("selector1._domainkey.example.com") && new.contains("dir_meta"), "the record, and the log of the statements: {new}");
    let (ok, set) = run(&config, &["Set-DkimSigningConfig", "example.com", "-Enabled", "$true"]);
    assert!(!ok && set.contains("can't be enabled"), "{set}");
    let store = Store::open(&data).await.unwrap();
    store.update_dkim(|s| { s.configs[0].enabled = true; Ok(()) }).await.unwrap();
    let (ok, rotate) = run(&config, &["Rotate-DkimSigningConfig", "example.com", "-Verbose", "-Debug"]);
    assert!(ok && rotate.contains("selector2._domainkey.example.com"), "{rotate}");
    let (ok, get) = run(&config, &["Get-DkimSigningConfig", "--fl"]);
    assert!(ok && get.contains("Selector2PublicKey"), "{get}");
    let set_now = store.load_dkim().await.unwrap();
    for s in [Selector::Selector1, Selector::Selector2] {
        let key = set_now.private_key(&set_now.configs[0], s).unwrap().pkcs8();
        // Any part of it, in base64 at whichever offset, or as the bytes of a Debug output. The public part of the key is
        // in the middle of PKCS#8, so the end is looked at: there are the secret numbers.
        let tail = &key[key.len() - 60..];
        let bytes = format!("{:?}", &tail[..20]);
        let parts = [STANDARD.encode(&tail[..57]), STANDARD.encode(&tail[1..58]), STANDARD.encode(&tail[2..59]), STANDARD.encode(key)[1200..1240].to_owned(), bytes.trim_matches(['[', ']']).to_owned()];
        for (name, out) in [("New", &new), ("Set", &set), ("Rotate", &rotate), ("Get", &get)] {
            assert!(!out.contains("PRIVATE KEY") && !parts.iter().any(|p| out.contains(p.as_str())), "{name} shows a private key");
        }
    }
}
