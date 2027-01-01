//! The server and the command line are two processes on one store: what one of them saves must not drop what the other
//! saved meanwhile. This test process stands for the server (it runs the cmdlets as the admin center does, on its own
//! `Store`); the command line is the real binary.

use std::{
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use ex_directory::shell::{Env, run};
use ex_store::Store;

fn command_line(config: &Path, args: &[&str]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_exmail")).arg("-c").arg(config).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap()
}

fn finished(child: Child) {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

async fn server(store: &Store, env: &Env, args: &[&str]) {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    if let Err(e) = run(store, env, &args, &mut Vec::new(), &mut Vec::new()).await {
        panic!("{args:?}: {}", e.0);
    }
}

fn tag(name: &str) -> [&str; 9] {
    ["New-RetentionPolicyTag", "-Name", name, "-Type", "Personal", "-AgeLimitForRetention", "30", "-RetentionAction", "DeleteAndAllowRecovery"]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_and_the_command_line_keep_each_others_changes() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let config = dir.path().join("exmail.toml");
    std::fs::write(&config, format!("hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n", data.display())).unwrap();
    let store = Store::open(&data).await.unwrap();
    let env = Env {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: data.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let bob = store.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    // The lists are there before anyone changes them.
    server(&store, &env, &tag("ZZ first")).await;

    // The write lock is held for a while, so that every writer has read the old value before the first one saves: the
    // server's cmdlets for certain, the command line's as soon as its processes are up.
    let (held, lock_is_held) = mpsc::channel();
    let holder = {
        let store = store.clone();
        tokio::spawn(async move {
            store
                .update_dir_meta("zz.hold", |_| {
                    held.send(()).unwrap();
                    std::thread::sleep(Duration::from_secs(4));
                    Ok(None)
                })
                .await
                .unwrap();
        })
    };
    lock_is_held.recv().unwrap();
    let children = [
        command_line(&config, &tag("ZZ cli 1")),
        command_line(&config, &tag("ZZ cli 2")),
        command_line(&config, &["Set-CASMailbox", "-Identity", "bob", "-OWAEnabled", "$false"]),
        command_line(&config, &["Set-TransportConfig", "-MaxReceiveSize", "20MB"]),
    ];
    let (a, b, c) = (tag("ZZ server"), ["Set-CASMailbox", "-Identity", "bob", "-ActiveSyncEnabled", "$false"], ["Set-TransportConfig", "-MaxSendSize", "21MB"]);
    tokio::join!(
        ex_store::apart(server(&store, &env, &a)),
        ex_store::apart(server(&store, &env, &b)),
        ex_store::apart(server(&store, &env, &c))
    );
    holder.await.unwrap();
    for child in children {
        finished(child);
    }

    let tags = ex_directory::retention::load_tags(&store).await.unwrap();
    for name in ["ZZ first", "ZZ cli 1", "ZZ cli 2", "ZZ server"] {
        assert!(tags.iter().any(|t| t.name == name), "{name} was dropped");
    }
    let switches = ex_directory::casmailbox::load(&store, bob).await.unwrap();
    assert!(!switches.owa && !switches.active_sync, "{switches:?}");
    let transport = ex_directory::transport::config::load(&store).await.unwrap();
    assert_eq!((transport.max_receive_size, transport.max_send_size), (Some(20 << 20), Some(21 << 20)));
}
