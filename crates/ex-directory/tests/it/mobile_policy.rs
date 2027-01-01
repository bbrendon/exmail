//! `Get-/New-/Set-/Remove-MobileDeviceMailboxPolicy` and the assignment of a policy to a mailbox
//! (`Set-CASMailbox -ActiveSyncMailboxPolicy`), end to end on a store. The expected output is the lab Exchange SE's
//! (`Get-MobileDeviceMailboxPolicy | fl`, GUIDs, dates and the DN left out).

use ex_directory::mobilepolicy;
use ex_directory::shell::{Env, run};
use ex_store::Store;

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
    async fn try_run(&self, line: &str) -> Result<String, String> {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&self.store, &self.env, &args, &mut out, &mut err)
            .await
            .map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }
    async fn ok(&self, line: &str) -> String {
        self.try_run(line).await.unwrap_or_else(|e| panic!("{line}: {e}"))
    }
    async fn err(&self, line: &str) -> String {
        self.try_run(line).await.expect_err(line)
    }
    async fn id(&self, address: &str) -> i64 {
        self.store.account_by_address(address).await.unwrap().unwrap().id
    }
}

/// The `Name : Value` pairs of a Format-List output (wrapped values joined).
fn pairs(out: &str) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    for l in out.lines() {
        if let Some((k, val)) = l.split_once(" : ").or_else(|| l.strip_suffix(" :").map(|k| (k, ""))) {
            let k = k.trim();
            if !k.is_empty() && !k.contains(' ') {
                v.push((k.to_owned(), val.split_whitespace().collect::<Vec<_>>().join(" ")));
            }
        }
    }
    v
}

/// The properties of `Get-MobileDeviceMailboxPolicy Default | fl` on the lab Exchange SE (GUIDs, dates, the DN
/// and the object category are `*`).
const LAB_DEFAULT: &[(&str, &str)] = &[
    ("AllowNonProvisionableDevices", "True"),
    ("AlphanumericPasswordRequired", "False"),
    ("AttachmentsEnabled", "True"),
    ("DeviceEncryptionEnabled", "False"),
    ("RequireStorageCardEncryption", "False"),
    ("PasswordEnabled", "False"),
    ("PasswordRecoveryEnabled", "False"),
    ("DevicePolicyRefreshInterval", "Unlimited"),
    ("AllowSimplePassword", "True"),
    ("MaxAttachmentSize", "Unlimited"),
    ("WSSAccessEnabled", "True"),
    ("UNCAccessEnabled", "True"),
    ("MinPasswordLength", ""),
    ("MaxInactivityTimeLock", "Unlimited"),
    ("MaxPasswordFailedAttempts", "Unlimited"),
    ("PasswordExpiration", "Unlimited"),
    ("PasswordHistory", "0"),
    ("IsDefault", "True"),
    ("AllowApplePushNotifications", "True"),
    ("AllowMicrosoftPushNotifications", "True"),
    ("AllowGooglePushNotifications", "True"),
    ("AllowStorageCard", "True"),
    ("AllowCamera", "True"),
    ("RequireDeviceEncryption", "False"),
    ("AllowUnsignedApplications", "True"),
    ("AllowUnsignedInstallationPackages", "True"),
    ("AllowWiFi", "True"),
    ("AllowTextMessaging", "True"),
    ("AllowPOPIMAPEmail", "True"),
    ("AllowIrDA", "True"),
    ("RequireManualSyncWhenRoaming", "False"),
    ("AllowDesktopSync", "True"),
    ("AllowHTMLEmail", "True"),
    ("RequireSignedSMIMEMessages", "False"),
    ("RequireEncryptedSMIMEMessages", "False"),
    ("AllowSMIMESoftCerts", "True"),
    ("AllowBrowser", "True"),
    ("AllowConsumerEmail", "True"),
    ("AllowRemoteDesktop", "True"),
    ("AllowInternetSharing", "True"),
    ("AllowBluetooth", "Allow"),
    ("MaxCalendarAgeFilter", "All"),
    ("MaxEmailAgeFilter", "All"),
    ("RequireSignedSMIMEAlgorithm", "SHA1"),
    ("RequireEncryptionSMIMEAlgorithm", "TripleDES"),
    ("AllowSMIMEEncryptionAlgorithmNegotiation", "AllowAnyAlgorithmNegotiation"),
    ("MinPasswordComplexCharacters", "1"),
    ("MaxEmailBodyTruncationSize", "Unlimited"),
    ("MaxEmailHTMLBodyTruncationSize", "Unlimited"),
    ("UnapprovedInROMApplicationList", "{}"),
    ("ApprovedApplicationList", "{}"),
    ("AllowExternalDeviceManagement", "False"),
    ("MobileOTAUpdateMode", "MinorVersionUpdates"),
    ("AllowMobileOTAUpdate", "True"),
    ("IrmEnabled", "True"),
    ("AdminDisplayName", ""),
    ("ExchangeVersion", "0.1 (8.0.535.0)"),
    ("Name", "Default"),
    ("DistinguishedName", "*"),
    ("Identity", "Default"),
    ("Guid", "*"),
    ("ObjectCategory", "*"),
    ("ObjectClass", "{top, msExchRecipientTemplate, msExchMobileMailboxPolicy}"),
    ("WhenChanged", "*"),
    ("WhenCreated", "*"),
    ("WhenChangedUTC", "*"),
    ("WhenCreatedUTC", "*"),
    ("OrganizationId", ""),
    ("Id", "Default"),
    ("OriginatingServer", "*"),
    ("IsValid", "True"),
    ("ObjectState", "Unchanged"),
];

#[tokio::test]
async fn the_default_policy_equals_the_labs() {
    let l = lab().await;
    let out = l.ok("Get-MobileDeviceMailboxPolicy --fl").await;
    let got = pairs(&out);
    assert_eq!(got.len(), LAB_DEFAULT.len(), "{out}");
    for ((gk, gv), (wk, wv)) in got.iter().zip(LAB_DEFAULT) {
        assert_eq!(gk, wk, "{out}");
        if *wv != "*" {
            assert_eq!(gv, wv, "{gk}");
        }
    }
    // The only default policy, found by name or GUID.
    let all = mobilepolicy::load(&l.store).await.unwrap();
    assert_eq!(all.len(), 1);
    assert!(all[0].is_default);
    let by_guid = l.ok(&format!("Get-MobileDeviceMailboxPolicy {} --fl", all[0].guid)).await;
    assert!(by_guid.contains("Default"));
}

#[tokio::test]
async fn new_set_get_remove_follow_the_tasks() {
    let l = lab().await;
    // A new policy has the schema defaults (AllowNonProvisionableDevices false), not the Default policy's values.
    let out = l.ok("New-MobileDeviceMailboxPolicy -Name Strict -PasswordEnabled $true -MinPasswordLength 6 -MaxPasswordFailedAttempts 8 -DevicePolicyRefreshInterval 01:00:00 -MaxAttachmentSize 5000 -AllowCamera $false -AllowBluetooth HandsfreeOnly -MaxEmailAgeFilter OneWeek --fl").await;
    let p = pairs(&out);
    let get = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap();
    assert_eq!(get("AllowNonProvisionableDevices"), "False");
    assert_eq!(get("IsDefault"), "False");
    assert_eq!(get("PasswordEnabled"), "True");
    assert_eq!(get("MinPasswordLength"), "6");
    assert_eq!(get("MaxPasswordFailedAttempts"), "8");
    assert_eq!(get("DevicePolicyRefreshInterval"), "01:00:00");
    assert_eq!(get("MaxAttachmentSize"), "4.883 KB (5,000 bytes)");
    assert_eq!(get("AllowBluetooth"), "HandsfreeOnly");
    assert_eq!(get("MaxEmailAgeFilter"), "OneWeek");
    // The list: Default first, then the new one.
    let list = l.ok("Get-MobileDeviceMailboxPolicy --fl").await;
    assert!(list.find("Default").unwrap() < list.find("Strict").unwrap());
    // Names are unique (any case).
    let e = l.err("New-MobileDeviceMailboxPolicy -Name strict").await;
    assert!(e.contains("already exists") && e.contains("CN=strict,CN=Mobile Mailbox Policies"), "{e}");
    let e = l.err(&format!("New-MobileDeviceMailboxPolicy -Name {}", "Z".repeat(70))).await;
    assert!(e.contains("The length of the property is too long. The maximum length is 64 and the length of the value provided is 70."), "{e}");
    // Ranges: the texts of the lab.
    for (cmd, want) in [
        ("-MinPasswordLength 0", "The property, (0), is out of range. The valid range is from 1 to 16."),
        ("-MinPasswordLength 17", "The property, (17), is out of range. The valid range is from 1 to 16."),
        ("-MaxPasswordFailedAttempts 3", "The property, (3), is out of range. The valid range is from 4 to 16."),
        ("-MaxInactivityTimeLock 00:00:30", "The property, (00:00:30), is out of range. The valid range is from 00:01:00 to 01:00:00."),
        ("-DevicePolicyRefreshInterval 00:00:01.5", "The property value must be an integer multiple of the unit '00:00:01'. The current value is '00:00:01.5000000'."),
        ("-MaxAttachmentSize 2097152KB", "The property, (2 GB (2,147,483,648 bytes)), is out of range. The valid range is from 0 B (0 bytes) to 2 GB (2,147,482,624 bytes)."),
        ("-PasswordHistory 51", "The property, (51), is out of range. The valid range is from 0 to 50."),
        ("-MinPasswordComplexCharacters 5", "The property, (5), is out of range. The valid range is from 1 to 4."),
        ("-MaxEmailBodyTruncationSize -1", "The property, (-1), is out of range. The valid range is from 0 to 2147483647."),
    ] {
        let e = l.err(&format!("Set-MobileDeviceMailboxPolicy Strict {cmd}")).await;
        assert!(e.contains(want), "{cmd}: {e}");
    }
    // `-PasswordEnabled $false` alone puts the password settings back (SetMobilePolicy.InternalProcessRecord).
    l.ok("Set-MobileDeviceMailboxPolicy Strict -PasswordEnabled $false").await;
    let p = pairs(&l.ok("Get-MobileDeviceMailboxPolicy Strict --fl").await);
    let get = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap().to_owned();
    assert_eq!(get("PasswordEnabled"), "False");
    assert_eq!(get("MinPasswordLength"), "");
    assert_eq!(get("MaxPasswordFailedAttempts"), "Unlimited");
    // Rename, duplicates.
    l.ok("Set-MobileDeviceMailboxPolicy Strict -Name Tight").await;
    assert!(l.err("Get-MobileDeviceMailboxPolicy Strict").await.contains("couldn't be found"));
    assert!(l.err("Set-MobileDeviceMailboxPolicy Tight -Name default").await.contains("already exists"));
    // Wildcards.
    let w = l.ok("Get-MobileDeviceMailboxPolicy Ti* --fl").await;
    let names: Vec<String> = pairs(&w).into_iter().filter(|(k, _)| k == "Name").map(|(_, v)| v).collect();
    assert_eq!(names, ["Tight"], "{w}");
    // Application lists.
    let h = "0123456789abcdef0123456789abcdef01234567";
    l.ok(&format!("Set-MobileDeviceMailboxPolicy Tight -ApprovedApplicationList {h}:app.exe -UnapprovedInROMApplicationList a,b")).await;
    let p = pairs(&l.ok("Get-MobileDeviceMailboxPolicy Tight --fl").await);
    assert!(p.iter().any(|(k, v)| k == "ApprovedApplicationList" && v.contains(&format!("{h}:app.exe"))));
    let e = l.err("Set-MobileDeviceMailboxPolicy Tight -ApprovedApplicationList c").await;
    assert!(e.contains("Failed to convert c from System.String"), "{e}");
    // Remove.
    l.ok("Remove-MobileDeviceMailboxPolicy Tight").await;
    assert!(l.err("Remove-MobileDeviceMailboxPolicy Tight").await.contains("couldn't be found"));
}

#[tokio::test]
async fn only_one_policy_is_the_default() {
    let l = lab().await;
    l.ok("New-MobileDeviceMailboxPolicy -Name Second -IsDefault $true").await;
    let all = mobilepolicy::load(&l.store).await.unwrap();
    assert_eq!(all.iter().filter(|p| p.is_default).count(), 1);
    assert!(all.iter().find(|p| p.name == "Second").unwrap().is_default);
    l.ok("Set-MobileDeviceMailboxPolicy Default -IsDefault $true").await;
    let all = mobilepolicy::load(&l.store).await.unwrap();
    assert_eq!(all.iter().filter(|p| p.is_default).count(), 1);
    assert!(all.iter().find(|p| p.name == "Default").unwrap().is_default);
    // Exchange only asks for confirmation when the default policy is removed: it goes, and none is the default.
    l.ok("Remove-MobileDeviceMailboxPolicy Default").await;
    let all = mobilepolicy::load(&l.store).await.unwrap();
    assert_eq!(all.len(), 1);
    assert!(mobilepolicy::default_policy(&all).is_none());
    // An emptied list stays empty: `Default` is not made again.
    l.ok("Remove-MobileDeviceMailboxPolicy Second").await;
    assert!(mobilepolicy::load(&l.store).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_mailbox_has_the_policy_assigned_to_it_or_the_default() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw").await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw").await;
    l.ok("New-MobileDeviceMailboxPolicy -Name Strict -AllowCamera $false").await;
    let cas = |who: &'static str| {
        let l = &l;
        async move {
            let p = pairs(&l.ok(&format!("Get-CASMailbox {who} --fl")).await);
            let g = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
            (g("ActiveSyncMailboxPolicy"), g("ActiveSyncMailboxPolicyIsDefaulted"))
        }
    };
    // Lab: an unassigned mailbox shows the default policy, defaulted.
    assert_eq!(cas("Ann").await, ("Default".to_owned(), "True".to_owned()));
    l.ok("Set-CASMailbox Ann -ActiveSyncMailboxPolicy Strict").await;
    assert_eq!(cas("Ann").await, ("Strict".to_owned(), "False".to_owned()));
    assert_eq!(cas("Bob").await, ("Default".to_owned(), "True".to_owned()));
    // The effective policy, the API of ex-eas.
    let ann = l.id("ann@contoso.com").await;
    let bob = l.id("bob@contoso.com").await;
    assert_eq!(mobilepolicy::effective(&l.store, ann).await.unwrap().unwrap().name, "Strict");
    assert_eq!(mobilepolicy::effective(&l.store, bob).await.unwrap().unwrap().name, "Default");
    // An explicit assignment of the default policy is not "defaulted".
    l.ok("Set-CASMailbox Bob -ActiveSyncMailboxPolicy Default").await;
    assert_eq!(cas("Bob").await, ("Default".to_owned(), "False".to_owned()));
    l.ok("Set-CASMailbox Bob -ActiveSyncMailboxPolicy $null").await;
    assert_eq!(cas("Bob").await, ("Default".to_owned(), "True".to_owned()));
    // Unknown policy: the text of ErrorMobileMailboxPolicyNotFound.
    let e = l.err("Set-CASMailbox Bob -ActiveSyncMailboxPolicy Nope").await;
    assert_eq!(e, "Exchange Mobile Device mailbox policy \"Nope\" wasn't found. Make sure you've typed the policy name correctly.");
    // Removing an assigned policy is allowed; the mailbox is back on the default policy.
    l.ok("Remove-MobileDeviceMailboxPolicy Strict").await;
    assert_eq!(cas("Ann").await, ("Default".to_owned(), "True".to_owned()));
    assert_eq!(mobilepolicy::effective(&l.store, ann).await.unwrap().unwrap().name, "Default");
    // New-Mailbox -ActiveSyncMailboxPolicy
    l.ok("New-MobileDeviceMailboxPolicy -Name Third").await;
    l.ok("New-Mailbox -Name Cy -UserPrincipalName cy@contoso.com -Password pw -ActiveSyncMailboxPolicy Third").await;
    assert_eq!(cas("Cy").await, ("Third".to_owned(), "False".to_owned()));
    let e = l.err("New-Mailbox -Name Dee -UserPrincipalName dee@contoso.com -Password pw -ActiveSyncMailboxPolicy Nope").await;
    assert!(e.contains("wasn't found"), "{e}");
}
