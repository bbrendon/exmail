//! `-MailTip` / `-MailTipTranslations` of the recipient cmdlets and the MailTips settings of `Set-OrganizationConfig` (lab 2026-12-24).
#![allow(dead_code)]
use ex_directory::shell::{Env, run};
use ex_directory::{Directory, Options};
use ex_store::Store;
use std::time::Duration;

struct Lab {
    _dir: tempfile::TempDir,
    store: Store,
    env: Env,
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
    Lab {
        _dir: dir,
        store,
        env,
    }
}

impl Lab {
    fn data(&self) -> &std::path::Path {
        self._dir.path()
    }
    /// Runs `cmd`, returns `(stdout, stderr)` or the error text.
    async fn try_run(&self, line: &str) -> Result<(String, String), String> {
        let args: Vec<String> = shlex(line);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err)
            .await
            .map_err(|e| e.0)?;
        Ok((
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        ))
    }
    async fn ok(&self, line: &str) -> String {
        match self.try_run(line).await {
            Ok((o, _)) => o,
            Err(e) => panic!("{line}: {e}"),
        }
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(line).await.expect_err(line)
    }
    async fn warn(&self, line: &str) -> String {
        self.try_run(line).await.unwrap().1
    }
    async fn id(&self, address: &str) -> i64 {
        self.store
            .account_by_address(address)
            .await
            .unwrap()
            .unwrap()
            .id
    }
    async fn snap(&self) -> std::sync::Arc<ex_directory::Snapshot> {
        Directory::with_options(
            self.store.clone(),
            Options {
                poll_interval: Duration::ZERO,
            },
        )
        .snapshot()
        .await
        .unwrap()
    }
}

fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shlex(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut cur, mut q, mut any) = (String::new(), None::<char>, false);
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn doc(t: &str) -> String {
    format!("<html>\r\n<body>\r\n{t}\r\n</body>\r\n</html>\r\n")
}

async fn tip_of(l: &Lab, cmd: &str, who: &str) -> (String, Vec<String>) {
    let snap = l.snap().await;
    let _ = cmd;
    let t = match snap.resolve(who).expect("recipient") {
        ex_directory::Recipient::Mailbox(a) => ex_directory::Target::Account(a.id),
        ex_directory::Recipient::Group(g) => ex_directory::Target::Group(g.id),
        ex_directory::Recipient::Contact { id, .. } => ex_directory::Target::Contact(id),
        ex_directory::Recipient::PublicFolder { .. } => panic!("public folder"),
    };
    let list = ex_directory::mailtip::entries(&snap.facts(t).unwrap().attrs);
    (ex_directory::mailtip::default_tip(&list).unwrap_or_default().to_owned(), ex_directory::mailtip::display(&list))
}

#[tokio::test]
async fn set_and_clear_the_tip_of_every_kind_of_recipient() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    l.ok("New-MailContact -Name cc -ExternalEmailAddress cc@ext.example.com").await;
    l.ok("New-DistributionGroup -Name grp").await;
    l.ok("New-DynamicDistributionGroup -Name dyn -IncludedRecipients MailboxUsers").await;
    for (set, get, who) in [
        ("Set-Mailbox ann", "Get-Mailbox ann", "ann@contoso.com"),
        ("Set-MailContact cc", "Get-MailContact cc", "cc@ext.example.com"),
        ("Set-DistributionGroup grp", "Get-DistributionGroup grp", "grp@contoso.com"),
        ("Set-DynamicDistributionGroup dyn", "Get-DynamicDistributionGroup dyn", "dyn@contoso.com"),
    ] {
        l.ok(&format!("{set} -MailTip 'ZZ test mail tip'")).await;
        let (tip, all) = tip_of(&l, set, who).await;
        assert_eq!(tip, doc("ZZ test mail tip"), "{set}");
        assert_eq!(all, vec![format!("default:{}", doc("ZZ test mail tip"))]);
        let out = l.ok(&format!("{get} --fl MailTip,MailTipTranslations")).await;
        assert!(out.contains("ZZ test mail tip"), "{get}: {out}");
        l.ok(&format!("{set} -MailTip ''")).await;
        assert!(tip_of(&l, set, who).await.1.is_empty(), "{set}");
    }
}

#[tokio::test]
async fn translations_and_the_lab_errors() {
    let l = lab().await;
    l.ok("New-MailContact -Name cc -ExternalEmailAddress cc@ext.example.com").await;
    let who = "cc@ext.example.com";
    l.ok("Set-MailContact cc -MailTipTranslations default:hello,de:hallo,fr-FR:astuce").await;
    let (tip, all) = tip_of(&l, "", who).await;
    assert_eq!(tip, doc("hello"));
    // The newest entry comes first (lab: `{fr-FR, de, default}` for the list given as `default, de, fr-FR`... reversed).
    assert_eq!(all, vec![format!("fr-FR:{}", doc("astuce")), format!("de:{}", doc("hallo")), format!("default:{}", doc("hello"))]);
    assert_eq!(l.err("Set-MailContact cc -MailTipTranslations fr:a").await, "You can't set MailTipTranslations without setting a default MailTip.");
    assert!(l.err("Set-MailContact cc -MailTipTranslations foo").await.starts_with("Cannot bind parameter 'MailTipTranslations' to the target. Exception setting \"MailTipTranslations\": \"A MailTip translation must consist of"));
    assert_eq!(l.err("Set-MailContact cc -MailTip x -MailTipTranslations default:a,fr:b").await, "More than one culture-neutral MailTip translation was specified.");
    assert_eq!(l.err("Set-MailContact cc -MailTip ''").await, "You can't remove the default MailTip while MailTipTranslations still exists.");
    assert_eq!(l.err(&format!("Set-MailContact cc -MailTip {}", "a".repeat(176))).await, "A MailTip can't exceed 175 displayed characters.");
    assert_eq!(l.err("Set-MailContact cc -MailTip '<b></b>'").await, "The content of a MailTip must not be empty.");
    // A new default tip replaces the default entry and keeps the translations; it is the newest.
    l.ok("Set-MailContact cc -MailTip newdef").await;
    let (tip, all) = tip_of(&l, "", who).await;
    assert_eq!(tip, doc("newdef"));
    assert_eq!(all[0], format!("default:{}", doc("newdef")));
    assert_eq!(all.len(), 3);
    // `@{Add=...}` keeps the other entries.
    l.ok("Set-MailContact cc -MailTipTranslations @{Add=pt:dica}").await;
    assert_eq!(tip_of(&l, "", who).await.1.len(), 4);
    l.ok("Set-MailContact cc -MailTipTranslations $null").await;
    assert!(tip_of(&l, "", who).await.1.is_empty());
}

#[tokio::test]
async fn html_is_made_safe() {
    let l = lab().await;
    l.ok("New-MailContact -Name cc -ExternalEmailAddress cc@ext.example.com").await;
    l.ok("Set-MailContact cc -MailTip '<b>bold</b> x<script>alert(1)</script>'").await;
    let (tip, _) = tip_of(&l, "", "cc@ext.example.com").await;
    assert!(tip.contains("<b>bold</b> x") && !tip.contains("script"), "{tip}");
    // White space alone clears the tip.
    l.ok("Set-MailContact cc -MailTip '   '").await;
    assert!(tip_of(&l, "", "cc@ext.example.com").await.1.is_empty());
}

#[tokio::test]
async fn organization_settings_have_the_lab_defaults_and_persist() {
    let l = lab().await;
    let out = sq(&l.ok("Get-OrganizationConfig --fl MailTipsAllTipsEnabled,MailTipsExternalRecipientsTipsEnabled,MailTipsGroupMetricsEnabled,MailTipsLargeAudienceThreshold,MailTipsMailboxSourcedTipsEnabled").await);
    for (k, v) in [("MailTipsAllTipsEnabled", "True"), ("MailTipsExternalRecipientsTipsEnabled", "False"), ("MailTipsGroupMetricsEnabled", "True"), ("MailTipsLargeAudienceThreshold", "25"), ("MailTipsMailboxSourcedTipsEnabled", "True")] {
        assert!(out.contains(&format!("{k} : {v}")), "{k}: {out}");
    }
    l.ok("Set-OrganizationConfig -MailTipsExternalRecipientsTipsEnabled $true -MailTipsLargeAudienceThreshold 3 -MailTipsGroupMetricsEnabled $false -MailTipsMailboxSourcedTipsEnabled $false -MailTipsAllTipsEnabled $false").await;
    let o = l.store.mailtips_org().await.unwrap();
    assert_eq!((o.all_tips_enabled, o.external_recipients_tips_enabled, o.group_metrics_enabled, o.large_audience_threshold, o.mailbox_sourced_tips_enabled), (false, true, false, 3, false));
    assert_eq!(l.err("Set-OrganizationConfig -MailTipsLargeAudienceThreshold 1001").await, "Cannot bind parameter 'MailTipsLargeAudienceThreshold' to the target. Exception setting \"MailTipsLargeAudienceThreshold\": \"The property, (1001), is out of range. The valid range is from 0 to 1000.\"");
    l.ok("Set-OrganizationConfig -MailTipsLargeAudienceThreshold 0").await;
    assert_eq!(l.store.mailtips_org().await.unwrap().large_audience_threshold, 0);
}
