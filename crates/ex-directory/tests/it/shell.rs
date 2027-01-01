//! The Exchange Management Shell commands, end to end on a store: the parameters bind like PowerShell binds them, the
//! output is the cmdlet's default view, the errors have Exchange's texts, and the directory behaves as configured.

use ex_directory::shell::{Env, run};
use ex_directory::{Directory, Options, Refusal, SenderContext, Sender};
use ex_store::Store;
use std::time::Duration;
use chrono::TimeZone;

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

/// Collapses runs of white space: the values of a Format-List output without the column alignment.
fn sq(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits like a shell: spaces separate, single and double quotes group.
fn shlex(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (Vec::new(), String::new(), None, false);
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => q = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                any = true;
            }
            (None, ' ') => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[tokio::test]
async fn send_connectors_follow_the_send_connector_tasks() {
    let l = lab().await;
    // A connector for all domains through a smart host: DNSRoutingEnabled follows from the smart hosts.
    let out = l.ok("New-SendConnector -Name Gateway -AddressSpaces * -SmartHosts relay.contoso.com,10.1.2.3 -SmartHostAuthMechanism BasicAuthRequireTLS -AuthenticationCredential relayuser:pw1 -Port 587").await;
    assert_eq!(
        out,
        "\nIdentity AddressSpaces Enabled\n-------- ------------- -------\nGateway  {smtp:*;1}    True   \n\n"
    );
    let o = sq(&l.ok("Get-SendConnector Gateway --fl").await);
    for want in [
        "DNSRoutingEnabled : False",
        "SmartHosts : {relay.contoso.com, [10.1.2.3]}",
        "SmartHostAuthMechanism : BasicAuthRequireTLS",
        "AuthenticationCredential : System.Management.Automation.PSCredential",
        "Port : 587",
        "MaxMessageSize : 35 MB (36,700,160 bytes)",
        "Enabled : True",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    assert!(!o.contains("pw1"), "the password is never shown");
    // Without smart hosts the connector routes by DNS.
    l.ok("New-SendConnector -Name Direct -AddressSpaces contoso.org;5 -Internal")
        .await;
    let o = sq(&l.ok("Get-SendConnector Direct --fl").await);
    assert!(
        o.contains("DNSRoutingEnabled : True")
            && o.contains("MaxMessageSize : Unlimited")
            && o.contains("AddressSpaces : {smtp:contoso.org;5}"),
        "{o}"
    );
    // Errors of the tasks and of SmtpSendConnectorConfig.ValidateWrite.
    assert_eq!(
        l.err("New-SendConnector -Name Gateway -AddressSpaces *")
            .await,
        "Active Directory operation failed on dc1.contoso.com. The object 'CN=Gateway,CN=Connections,CN=Exchange Routing Group (DWBGZMFD01QNBJR),CN=Routing Groups,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,DC=contoso,DC=com' already exists."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X").await,
        "Cannot process command because of one or more missing mandatory parameters: AddressSpaces."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -DNSRoutingEnabled $false")
            .await,
        "You must specify a smart host if you are not using DNS to route mails."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -DNSRoutingEnabled $true -SmartHosts relay.contoso.com").await,
        "You must not set the DNSRoutingEnabled parameter to $true if smart hosts are used."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -SmartHosts relay.contoso.com -SmartHostAuthMechanism BasicAuth").await,
        "Credentials must be provided if the authentication mechanism is set to Basic Authentication or Basic Authentication over TLS."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -SmartHostAuthMechanism BasicAuth")
            .await,
        "You must set the DNSRoutingEnabled parameter to $false to be able to specify SmartHostAuthMechanism."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -RequireTLS $true -IgnoreSTARTTLS $true")
            .await,
        "RequireTLS and IgnoreTLS can't both be set."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -TlsAuthLevel EncryptionOnly")
            .await,
        "The TLSAuthLevel parameter can't be set if the RequireTLS parameter is set to $false."
    );
    assert_eq!(
        l.err("New-SendConnector -Name X -AddressSpaces * -Internet -Internal")
            .await,
        "At most one of the following parameters can be specified: -usage, -internet, -internal, -partner, -custom."
    );
    assert!(
        l.err("New-SendConnector -Name X -AddressSpaces contoso.com;101")
            .await
            .ends_with("Error: \"Cost value must be from 1 through 100.\"")
    );
    assert!(
        l.err("New-SendConnector -Name X -AddressSpaces * -SmartHosts 'a b'")
            .await
            .contains("\"a b\" is not a valid IP address or host name.")
    );
    assert!(
        l.err("New-SendConnector -Name X -AddressSpaces * -SmartHostAuthMechanism Kerberos")
            .await
            .contains("Unable to match the identifier name Kerberos")
    );
    // Set: a smart host connector becomes a DNS connector (the smart hosts are cleared), and back.
    assert_eq!(
        l.err("Set-SendConnector Direct -SmartHosts relay.contoso.com")
            .await,
        "You must not set the DNSRoutingEnabled parameter to $true if smart hosts are used."
    );
    l.ok("Set-SendConnector Direct -DNSRoutingEnabled $false -SmartHosts relay.contoso.com -Enabled $false").await;
    let o = sq(&l.ok("Get-SendConnector Direct --fl").await);
    assert!(
        o.contains("DNSRoutingEnabled : False")
            && o.contains("Enabled : False")
            && o.contains("SmartHosts : {relay.contoso.com}"),
        "{o}"
    );
    l.ok("Set-SendConnector Direct -DNSRoutingEnabled $true")
        .await;
    let o = sq(&l.ok("Get-SendConnector Direct --fl").await);
    assert!(
        o.contains("DNSRoutingEnabled : True") && o.contains("SmartHosts : {}"),
        "{o}"
    );
    l.ok("Set-SendConnector Gateway -AddressSpaces '@{Add=\"example.net;2\"}'")
        .await;
    assert!(
        sq(&l.ok("Get-SendConnector Gateway --fl").await)
            .contains("AddressSpaces : {smtp:*;1, smtp:example.net;2}")
    );
    // Get / Remove.
    assert_eq!(
        l.err("Get-SendConnector Nope").await,
        "The operation couldn't be performed because object 'Nope' couldn't be found on 'dc1.contoso.com'."
    );
    l.ok("Remove-SendConnector Direct").await;
    assert_eq!(
        l.err("Remove-SendConnector Direct").await,
        "The operation couldn't be performed because object 'Direct' couldn't be found on 'dc1.contoso.com'."
    );
    assert_eq!(
        l.ok("Get-SendConnector")
            .await
            .lines()
            .filter(|x| x.starts_with("Gateway"))
            .count(),
        1
    );
}

#[tokio::test]
async fn new_mailbox_names_addresses_and_default_view() {
    let l = lab().await;
    let out = l
        .ok("New-Mailbox -Name 'Alice A' -UserPrincipalName alice@contoso.com -Password secret1")
        .await;
    assert_eq!(
        out,
        "\nName    Alias  ServerName ProhibitSendQuota\n----    -----  ---------- -----------------\nAlice A AliceA dc1        Unlimited        \n\n"
    );
    // The address policy: alias@domain, and a number from 2 when taken; the alias itself may repeat.
    l.ok("New-Mailbox -Shared -Name help").await;
    l.ok("New-Mailbox -Shared -Name help-two -Alias help").await;
    l.ok("New-Mailbox -Shared -Name help-three -Alias help")
        .await;
    let addrs: Vec<String> = ["help-two", "help-three"]
        .iter()
        .map(|n| n.to_string())
        .collect();
    let snap = l.snap().await;
    let primary = |name: &str| {
        snap.accounts()
            .find(|a| a.name() == name)
            .unwrap()
            .address
            .clone()
    };
    assert_eq!(
        (primary("help"), primary(&addrs[0]), primary(&addrs[1])),
        (
            "help@contoso.com".into(),
            "help2@contoso.com".into(),
            "help3@contoso.com".into()
        )
    );
    // The password is hashed by the callback and only users get one.
    assert_eq!(
        l.store
            .account(l.id("alicea@contoso.com").await)
            .await
            .unwrap()
            .password_hash
            .as_deref(),
        Some("hash:secret1")
    );
    assert!(
        l.store
            .account(l.id("help@contoso.com").await)
            .await
            .unwrap()
            .password_hash
            .is_none()
    );
    // Errors.
    assert_eq!(
        l.err("New-Mailbox -Shared -Name help").await,
        "Active Directory operation failed on dc1.contoso.com. The object 'CN=help,CN=Users,DC=contoso,DC=com' already exists."
    );
    assert_eq!(
        l.err("New-Mailbox -Name x").await,
        "Cannot process command because of one or more missing mandatory parameters: UserPrincipalName, Password."
    );
    assert_eq!(
        l.err("New-Mailbox -Shared -Room -Name x").await,
        "Parameter set cannot be resolved using the specified named parameters."
    );
    assert_eq!(
        l.err("New-Mailbox -Shared -Name y -Bogus 1").await,
        "A parameter cannot be found that matches parameter name 'Bogus'."
    );
    assert_eq!(
        l.err("New-Mailbox -Shared -Name ''").await,
        "Cannot bind argument to parameter 'Name' because it is an empty string."
    );
    assert_eq!(
        l.err("New-Mailbox -Shared -Name z -PrimarySmtpAddress help@contoso.com")
            .await,
        "The proxy address \"SMTP:help@contoso.com\" is already being used by the proxy addresses or LegacyExchangeDN of \"contoso.com/Users/help\". Please choose another proxy address."
    );
    assert_eq!(
        l.err("Get-Mailbox nosuch").await,
        "The operation couldn't be performed because object 'nosuch' couldn't be found on 'dc1.contoso.com'."
    );
    assert_eq!(
        l.err("Get-Mailbox -ResultSize abc").await,
        "Cannot process argument transformation on parameter 'ResultSize'. Cannot convert value \"abc\" to type \"Microsoft.Exchange.Data.Unlimited`1[System.UInt32]\". Error: \"Input string was not in a correct format.\""
    );
    // Several matches are ambiguous.
    assert_eq!(
        l.err("Get-Mailbox help").await,
        "The operation couldn't be performed because 'help' matches multiple entries."
    );
}

#[tokio::test]
async fn mailbox_permissions_deny_automapping_and_send_as() {
    let l = lab().await;
    l.ok("New-Mailbox -Shared -Name help").await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Name Carol -UserPrincipalName carol@contoso.com -Password pw")
        .await;
    l.ok("New-DistributionGroup -Name Staff -Type Security -Members Bob,Carol")
        .await;
    let (help, bob, carol) = (
        l.id("help@contoso.com").await,
        l.id("bob@contoso.com").await,
        l.id("carol@contoso.com").await,
    );

    l.ok("Add-MailboxPermission help -User Staff -AccessRights FullAccess -AutoMapping:$false")
        .await;
    let snap = l.snap().await;
    assert!(
        snap.can_open(bob, help) && snap.can_open(carol, help),
        "through the group"
    );
    assert!(!snap.mailbox_access(bob, help).automap);
    // An explicit deny wins over the group's allow.
    l.ok("Add-MailboxPermission help -User Bob -AccessRights FullAccess -Deny")
        .await;
    let snap = l.snap().await;
    assert!(!snap.can_open(bob, help) && snap.can_open(carol, help));
    let table = l.ok("Get-MailboxPermission help").await;
    assert!(
        table.contains("NT AUTHORITY\\SELF")
            && table.contains("CONTOSO\\Bob")
            && table.contains("CONTOSO\\Staff"),
        "{table}"
    );
    // Duplicates and missing entries are warnings.
    assert_eq!(
        l.warn("Add-MailboxPermission help -User Bob -AccessRights FullAccess -Deny")
            .await,
        "WARNING: The appropriate access control entry is already present on the object \"CN=help,CN=Users,DC=contoso,DC=com\" for account \"CONTOSO\\Bob\".\n"
    );
    assert!(
        l.warn("Remove-MailboxPermission help -User Carol -AccessRights FullAccess")
            .await
            .starts_with("WARNING: Can't remove the access control entry on the object")
    );
    l.ok("Remove-MailboxPermission help -User Bob -AccessRights FullAccess -Deny")
        .await;
    assert!(l.snap().await.can_open(bob, help));
    assert_eq!(
        l.err("Add-MailboxPermission help -User Bob -AccessRights SendAs")
            .await,
        "Setting the Send As permission for the mailbox doesn't work. Add the Send As permission using Add-ADPermission cmdlet."
    );
    assert_eq!(
        l.err("Add-MailboxPermission help -User nosuch -AccessRights FullAccess")
            .await,
        "User or group \"nosuch\" wasn't found. Please make sure you've typed it correctly."
    );

    // Send As: Add-ADPermission, with a group as the trustee, on a mailbox and on a group address.
    l.ok("Add-ADPermission help -User Staff -ExtendedRights Send-As")
        .await;
    let snap = l.snap().await;
    assert_eq!(
        snap.send_permission(carol, "help@contoso.com"),
        ex_directory::SendPermission::SendAs
    );
    assert_eq!(
        l.err("Add-ADPermission help -User Bob -ExtendedRights Bogus")
            .await,
        "Extended right \"Bogus\" was not found. Please make sure you have typed it correctly."
    );
    l.ok("New-DistributionGroup -Name Team").await;
    l.ok("Add-ADPermission Team -User Bob -ExtendedRights Send-As")
        .await;
    let snap = l.snap().await;
    assert_eq!(
        snap.send_permission(bob, "Team@contoso.com"),
        ex_directory::SendPermission::SendAs
    );
    assert_ne!(
        snap.send_permission(carol, "Team@contoso.com"),
        ex_directory::SendPermission::SendAs
    );
    l.ok("Remove-ADPermission Team -User Bob -ExtendedRights Send-As")
        .await;
    assert_ne!(
        l.snap().await.send_permission(bob, "Team@contoso.com"),
        ex_directory::SendPermission::SendAs
    );

    // Send on behalf accepts any recipient, including a distribution group.
    l.ok("Set-Mailbox help -GrantSendOnBehalfTo Team").await;
    assert!(
        l.ok("Get-Mailbox help --fl GrantSendOnBehalfTo")
            .await
            .contains("{contoso.com/Users/Team}")
    );
    l.ok("Set-Mailbox help -GrantSendOnBehalfTo $null").await;
}

#[tokio::test]
async fn recipient_permissions_grant_send_as() {
    let l = lab().await;
    l.ok("New-Mailbox -Shared -Name help").await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw")
        .await;
    let bob = l.id("bob@contoso.com").await;
    let t = l
        .ok("Add-RecipientPermission help -Trustee Bob -AccessRights SendAs")
        .await;
    assert!(
        t.contains("Trustee")
            && t.contains("AccessControlType")
            && t.contains("CONTOSO\\Bob")
            && t.contains("Allow")
            && t.contains("{SendAs}"),
        "{t}"
    );
    assert_eq!(
        l.snap().await.send_permission(bob, "help@contoso.com"),
        ex_directory::SendPermission::SendAs
    );
    assert!(
        l.warn("Add-RecipientPermission help -Trustee Bob -AccessRights SendAs")
            .await
            .starts_with("WARNING: The appropriate access control entry is already present")
    );
    let t = l.ok("Get-RecipientPermission help").await;
    assert!(
        t.contains("NT AUTHORITY\\SELF") && t.contains("CONTOSO\\Bob"),
        "{t}"
    );
    assert!(
        !l.ok("Get-RecipientPermission help -Trustee Bob")
            .await
            .contains("SELF")
    );
    assert!(
        l.err("Add-RecipientPermission help -Trustee Bob -AccessRights FullAccess")
            .await
            .contains("Microsoft.Exchange.Data.RecipientAccessRight")
    );
    assert!(
        l.err("Add-RecipientPermission nosuch -Trustee Bob -AccessRights SendAs")
            .await
            .contains("couldn't be found")
    );
    assert_eq!(
        l.err("Add-RecipientPermission help -Trustee nosuch -AccessRights SendAs")
            .await,
        "User or group \"nosuch\" wasn't found. Please make sure you've typed it correctly."
    );
    l.ok("Remove-RecipientPermission help -Trustee Bob -AccessRights SendAs")
        .await;
    assert_ne!(
        l.snap().await.send_permission(bob, "help@contoso.com"),
        ex_directory::SendPermission::SendAs
    );
    assert!(
        l.warn("Remove-RecipientPermission help -Trustee Bob -AccessRights SendAs")
            .await
            .starts_with("WARNING: Can't remove the access control entry")
    );
}

#[tokio::test]
async fn group_delivery_restrictions_follow_exchanges_order() {
    let l = lab().await;
    for n in ["Ann", "Ben", "Cid"] {
        l.ok(&format!(
            "New-Mailbox -Name {n} -UserPrincipalName {n}@contoso.com -Password pw"
        ))
        .await;
    }
    l.ok("New-DistributionGroup -Name Dl -Members Ann,Ben")
        .await;
    l.ok("New-DistributionGroup -Name Allowed -Members Cid")
        .await;
    let (ann, ben, cid) = (
        l.id("Ann@contoso.com").await,
        l.id("Ben@contoso.com").await,
        l.id("Cid@contoso.com").await,
    );
    let g = l.snap().await.group_by_name("Dl").unwrap().id;
    // Defaults: authenticated senders only, nothing else restricted.
    let snap = l.snap().await;
    assert_eq!(
        snap.check_group_sender(g, Sender::External),
        Err(Refusal::InternalOnly)
    );
    assert_eq!(snap.check_group_sender(g, Sender::Account(cid)), Ok(()));
    // The accept list is individuals and DL members; everybody else is refused.
    l.ok("Set-DistributionGroup Dl -AcceptMessagesOnlyFrom Ann -AcceptMessagesOnlyFromDLMembers Allowed").await;
    let snap = l.snap().await;
    assert_eq!(snap.check_group_sender(g, Sender::Account(ann)), Ok(()));
    assert_eq!(
        snap.check_group_sender(g, Sender::Account(cid)),
        Ok(()),
        "member of an allowed group"
    );
    assert_eq!(
        snap.check_group_sender(g, Sender::Account(ben)),
        Err(Refusal::SenderNotAllowed)
    );
    // A reject entry wins over the accept list, individually and through a group.
    l.ok("Set-DistributionGroup Dl -RejectMessagesFrom Ann")
        .await;
    assert_eq!(
        l.snap().await.check_group_sender(g, Sender::Account(ann)),
        Err(Refusal::SenderRejected)
    );
    l.ok("Set-DistributionGroup Dl -RejectMessagesFromDLMembers Allowed")
        .await;
    assert_eq!(
        l.snap().await.check_group_sender(g, Sender::Account(cid)),
        Err(Refusal::SenderGroupRejected)
    );
    // The lists are stored per kind and shown as AcceptMessagesOnlyFrom / ...DLMembers / ...SendersOrMembers.
    let show = l.ok("Get-DistributionGroup Dl --fl AcceptMessagesOnlyFrom,AcceptMessagesOnlyFromDLMembers,AcceptMessagesOnlyFromSendersOrMembers").await;
    let show = sq(&show);
    assert!(show.contains("AcceptMessagesOnlyFrom : {contoso.com/Users/Ann} AcceptMessagesOnlyFromDLMembers : {contoso.com/Users/Allowed}"), "{show}");
    let e = l.err("Set-DistributionGroup Dl -RejectMessagesFrom Ann -RejectMessagesFromSendersOrMembers Ben").await;
    assert!(e.contains("can't be specified at the same time"), "{e}");
    // Clearing the lists opens the group again.
    l.ok("Set-DistributionGroup Dl -RejectMessagesFromSendersOrMembers $null -AcceptMessagesOnlyFromSendersOrMembers $null -RequireSenderAuthenticationEnabled:$false").await;
    assert_eq!(
        l.snap().await.check_group_sender(g, Sender::External),
        Ok(())
    );
}

#[tokio::test]
async fn mailbox_delivery_restrictions_are_set_shown_and_enforced() {
    let l = lab().await;
    for n in ["Ann", "Ben", "Cid", "Box"] {
        l.ok(&format!("New-Mailbox -Name {n} -UserPrincipalName {n}@contoso.com -Password pw")).await;
    }
    l.ok("New-DistributionGroup -Name Allowed -Members Cid").await;
    let (ann, ben, cid, mbx) = (l.id("Ann@contoso.com").await, l.id("Ben@contoso.com").await, l.id("Cid@contoso.com").await, l.id("Box@contoso.com").await);
    let as_user = |a: i64| SenderContext { account: Some(a), authenticated: true, ..Default::default() };
    let anonymous = SenderContext { account: None, authenticated: false, ..Default::default() };
    assert_eq!(l.snap().await.check_mailbox_delivery(mbx, anonymous), Ok(()));

    l.ok("Set-Mailbox Box -AcceptMessagesOnlyFromSendersOrMembers Ann,Allowed").await;
    let snap = l.snap().await;
    assert_eq!(snap.check_mailbox_delivery(mbx, as_user(ann)), Ok(()));
    assert_eq!(snap.check_mailbox_delivery(mbx, as_user(cid)), Ok(()), "member of an accepted group");
    assert_eq!(snap.check_mailbox_delivery(mbx, as_user(ben)), Err(Refusal::SenderNotAllowed));
    assert_eq!(snap.check_mailbox_delivery(mbx, anonymous), Err(Refusal::SenderNotAllowed));
    let show = sq(&l.ok("Get-Mailbox Box --fl AcceptMessagesOnlyFrom,AcceptMessagesOnlyFromDLMembers").await);
    assert!(show.contains("AcceptMessagesOnlyFrom : {contoso.com/Users/Ann} AcceptMessagesOnlyFromDLMembers : {contoso.com/Users/Allowed}"), "{show}");

    l.ok("Set-Mailbox Box -RejectMessagesFrom Ann -RequireSenderAuthenticationEnabled $true").await;
    let snap = l.snap().await;
    assert_eq!(snap.check_mailbox_delivery(mbx, as_user(ann)), Err(Refusal::SenderRejected));
    assert_eq!(snap.check_mailbox_delivery(mbx, anonymous), Err(Refusal::InternalOnly));
    assert!(sq(&l.ok("Get-Mailbox Box --fl RequireSenderAuthenticationEnabled").await).contains("RequireSenderAuthenticationEnabled : True"));

    let e = l.err("Set-Mailbox Box -AcceptMessagesOnlyFrom Allowed").await;
    assert!(e.contains("\"Allowed\" isn't an individual recipient."), "{e}");
    let e = l.err("Set-Mailbox Box -AcceptMessagesOnlyFromDLMembers Ann").await;
    assert!(e.contains("\"Ann\" isn't a group."), "{e}");
    let e = l.err("Set-Mailbox Box -RejectMessagesFrom Ben -RejectMessagesFromSendersOrMembers Ben").await;
    assert!(e.contains("can't be specified at the same time"), "{e}");

    l.ok("Set-Mailbox Box -AcceptMessagesOnlyFromSendersOrMembers $null -RejectMessagesFromSendersOrMembers $null -RequireSenderAuthenticationEnabled $false").await;
    assert_eq!(l.snap().await.check_mailbox_delivery(mbx, anonymous), Ok(()));
}

#[tokio::test]
async fn group_semantics_types_restrictions_and_membership_errors() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-MailContact -Name Ext -ExternalEmailAddress ext@example.org")
        .await;
    assert_eq!(
        l.err("New-DistributionGroup -Name S -Type Security -MemberJoinRestriction Open")
            .await,
        "Members can't add themselves to security groups. Please set the group to Closed or Owner Approval for requests to join."
    );
    assert_eq!(
        l.err("New-DistributionGroup -Name S -Type Security -MemberDepartRestriction Open")
            .await,
        "Members can't remove themselves from security groups. Please set the group to Closed for requests to leave."
    );
    assert_eq!(
        l.err("New-DistributionGroup -Name S -RoomList -Type Security")
            .await,
        "Can't create room list \"S\". Room lists should not be security groups."
    );
    assert!(l.err("New-DistributionGroup -Name S -Type Bogus").await.contains("Unable to match the identifier name Bogus to a valid enumerator name. Specify one of the following enumerator names and try again:\nDistribution, Security"));
    // The default view, and the defaults of a distribution and a security group.
    let out = l.ok("New-DistributionGroup -Name Sec -Type Security").await;
    assert!(
        out.contains("Name DisplayName GroupType                  PrimarySmtpAddress"),
        "{out}"
    );
    assert!(out.contains("Universal, SecurityEnabled"));
    let dl = l.ok("New-DistributionGroup -Name Dl -ManagedBy Ann").await;
    assert!(
        dl.contains("Dl   Dl          Universal dl@contoso.com"),
        "{dl}"
    );
    let fl = l.ok("Get-DistributionGroup Dl --fl MemberJoinRestriction,MemberDepartRestriction,RequireSenderAuthenticationEnabled,ReportToOriginatorEnabled,ManagedBy").await;
    let fl = sq(&fl);
    assert!(
        fl.contains("MemberJoinRestriction : Closed")
            && fl.contains("MemberDepartRestriction : Open"),
        "{fl}"
    );
    assert!(
        fl.contains("RequireSenderAuthenticationEnabled : True")
            && fl.contains("ReportToOriginatorEnabled : True"),
        "{fl}"
    );
    assert!(fl.contains("ManagedBy : {contoso.com/Users/Ann}"));
    let sec = l
        .ok("Get-DistributionGroup Sec --fl MemberDepartRestriction")
        .await;
    assert!(sec.contains(": Closed"));
    // Members, with the errors of Add/Remove-DistributionGroupMember.
    l.ok("Add-DistributionGroupMember Dl -Member Ann").await;
    l.ok("Add-DistributionGroupMember Dl -Member Ext").await;
    assert_eq!(
        l.err("Add-DistributionGroupMember Dl -Member Ann").await,
        "The recipient \"Ann\" is already a member of the group \"contoso.com/Users/Dl\"."
    );
    assert_eq!(
        l.err("Remove-DistributionGroupMember Sec -Member Ann")
            .await,
        "The recipient \"Ann\" isn't a member of the group \"Sec\"."
    );
    assert_eq!(
        l.err("Add-DistributionGroupMember Dl -Member nosuch").await,
        "Couldn't find object \"nosuch\". Please make sure that it was spelled correctly or specify a different object."
    );
    let members = l.ok("Get-DistributionGroupMember Dl").await;
    assert!(
        members.contains("Ann  UserMailbox") && members.contains("Ext  MailContact"),
        "{members}"
    );
    // A room list accepts messages from its managers only.
    l.ok("New-DistributionGroup -Name Rooms -RoomList -ManagedBy Ann")
        .await;
    let rl = l
        .ok("Get-DistributionGroup Rooms --fl RecipientTypeDetails,AcceptMessagesOnlyFrom")
        .await;
    assert!(
        sq(&rl).contains(
            "RecipientTypeDetails : RoomList AcceptMessagesOnlyFrom : {contoso.com/Users/Ann}"
        ),
        "{rl}"
    );
    // Contacts.
    assert_eq!(
        l.err("New-MailContact -Name Bad -ExternalEmailAddress bogus")
            .await,
        "The address 'bogus' is invalid: \"bogus\" isn't a valid SMTP address. The domain name can't contain spaces and it has to have a prefix and a suffix, such as example.com."
    );
    l.ok("Set-User Ann -FirstName Ann -LastName Alpha -Department Sales -Manager Ext")
        .await;
    let u = l
        .ok("Get-User Ann --fl FirstName,LastName,Department,Manager")
        .await;
    let u = sq(&u);
    assert!(
        u.contains("FirstName : Ann") && u.contains("Manager : contoso.com/Users/Ext"),
        "{u}"
    );
    assert_eq!(
        l.err("Set-User Ann -Manager nosuch").await,
        "Couldn't find a user or contact with identity \"nosuch\"."
    );
}

#[tokio::test]
async fn dynamic_groups_use_opath_and_precanned_filters() {
    let l = lab().await;
    for (n, d) in [("Ann", "Sales"), ("Ben", "Sales"), ("Cid", "Eng")] {
        l.ok(&format!(
            "New-Mailbox -Name {n} -UserPrincipalName {n}@contoso.com -Password pw"
        ))
        .await;
        l.ok(&format!("Set-User {n} -Department {d}")).await;
    }
    l.ok("New-Mailbox -Shared -Name Help").await;
    l.ok("Set-User Help -Department Sales").await;
    // Precanned: IncludedRecipients and the conditions.
    l.ok("New-DynamicDistributionGroup -Name SalesUsers -IncludedRecipients MailboxUsers -ConditionalDepartment Sales").await;
    let g = l.snap().await.group_by_name("SalesUsers").unwrap().id;
    let snap = l.snap().await;
    let names = |ids: std::collections::BTreeSet<i64>| {
        ids.iter()
            .map(|i| snap.account(*i).unwrap().name().to_owned())
            .collect::<Vec<_>>()
    };
    // The shared mailbox has RecipientType UserMailbox too, like in Exchange.
    assert_eq!(
        names(snap.expand_group(g).accounts.clone()),
        ["Ann", "Ben", "Help"]
    );
    let show = l.ok("Get-DynamicDistributionGroup SalesUsers --fl IncludedRecipients,ConditionalDepartment,RecipientFilter").await;
    assert!(
        show.contains("IncludedRecipients    : MailboxUsers")
            && show.contains("ConditionalDepartment : {Sales}"),
        "{show}"
    );
    assert!(show.contains("RecipientFilter       : ((((Department -eq 'Sales') -and (RecipientType -eq 'UserMailbox'))) -and (-not(Name -like 'SystemMailbox{*'))"), "{show}");
    // Custom: RecipientFilter in OPATH; the exclusions are appended.
    l.ok("New-DynamicDistributionGroup -Name NotEng -RecipientFilter \"RecipientTypeDetails -eq 'UserMailbox' -and -not(Department -eq 'Eng')\"").await;
    let g = l.snap().await.group_by_name("NotEng").unwrap().id;
    assert_eq!(
        names(l.snap().await.expand_group(g).accounts.clone()),
        ["Ann", "Ben"]
    );
    // Preview, like Get-Recipient -RecipientPreviewFilter.
    let p = l
        .ok("Get-Recipient -RecipientPreviewFilter \"Department -eq 'Eng'\"")
        .await;
    assert!(p.contains("Cid  UserMailbox") && !p.contains("Ann"), "{p}");
    // The binder's and the parser's errors.
    assert_eq!(
        l.err("New-DynamicDistributionGroup -Name X").await,
        "Cannot process command because of one or more missing mandatory parameters: IncludedRecipients."
    );
    assert_eq!(
        l.err("New-DynamicDistributionGroup -Name X -IncludedRecipients MailboxUsers -RecipientFilter \"Name -eq 'a'\"").await,
        "Parameter set cannot be resolved using the specified named parameters."
    );
    assert_eq!(
        l.err("Get-Recipient -Filter \"Foo -eq 'x'\"").await,
        "Cannot bind parameter 'Filter' to the target. Exception setting \"Filter\": \"\"Foo\" is not a recognized filterable property. For a complete list of filterable properties see the command help.\n\"Foo -eq 'x'\" at position 1.\""
    );
    assert!(
        l.err("New-DynamicDistributionGroup -Name Y -RecipientFilter \"Department -match 'x'\"")
            .await
            .contains("\"-match\" is not a valid operator.")
    );
    assert!(
        l.err("New-DynamicDistributionGroup -Name Y -IncludedRecipients Bogus")
            .await
            .contains(
                "MailboxUsers, Resources, MailContacts, MailGroups, MailUsers, AllRecipients"
            )
    );
    // Set with new conditions rebuilds the filter.
    l.ok("Set-DynamicDistributionGroup SalesUsers -ConditionalDepartment Eng")
        .await;
    let g = l.snap().await.group_by_name("SalesUsers").unwrap().id;
    assert_eq!(
        names(l.snap().await.expand_group(g).accounts.clone()),
        ["Cid"]
    );
    let names_of_ddg = l.ok("Get-DynamicDistributionGroup").await;
    assert!(names_of_ddg.contains("SalesUsers") && names_of_ddg.contains("NotEng"));
}

#[tokio::test]
async fn calendar_processing_folder_permissions_and_junk_email() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Name Boss -UserPrincipalName boss@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Room -Name Board -ResourceCapacity 12")
        .await;
    let room = l.id("Board@contoso.com").await;
    // Defaults of a room, the validation and the stored values.
    let cp = l.ok("Get-CalendarProcessing Board").await;
    assert!(
        cp.contains("AutomateProcessing                  : AutoUpdate")
            && cp.contains("BookingWindowInDays                 : 180"),
        "{cp}"
    );
    assert!(
        cp.contains("MaximumDurationInMinutes            : 1440")
            && cp.contains("AllBookInPolicy                     : True"),
        "{cp}"
    );
    assert!(
        cp.ends_with("ObjectState                         : Unchanged\n\n"),
        "{cp}"
    );
    assert_eq!(
        l.err("Set-CalendarProcessing Board -BookingWindowInDays -5")
            .await,
        "Cannot bind parameter 'BookingWindowInDays' to the target. Exception setting \"BookingWindowInDays\": \"The property, (-5), is out of range. The valid range is from 0 to 1080.\""
    );
    assert!(
        l.err("Set-CalendarProcessing Board -ConflictPercentageAllowed 101")
            .await
            .contains("The valid range is from 0 to 100.")
    );
    l.ok("Set-CalendarProcessing Board -MaximumDurationInMinutes 0 -AllowConflicts:$true -AutomateProcessing AutoUpdate -ResourceDelegates Boss -AllBookInPolicy:$false -BookInPolicy Ann").await;
    let cfg = l.snap().await.calendar_configuration(room).unwrap();
    assert_eq!(
        (
            cfg.maximum_duration_in_minutes,
            cfg.allow_conflicts,
            cfg.all_book_in_policy
        ),
        (0, true, false)
    );
    assert_eq!(cfg.book_in_policy, vec!["ann@contoso.com".to_owned()]);
    assert_eq!(
        l.snap().await.booking_delegates(room),
        vec![l.id("Boss@contoso.com").await]
    );
    assert_eq!(
        l.err("Set-CalendarProcessing Ann -ResourceDelegates Boss")
            .await,
        "ResourceDelegates can only be enabled on resource mailboxes."
    );
    assert!(
        l.err("Set-CalendarProcessing Board -AutomateProcessing Bogus")
            .await
            .contains("None, AutoUpdate, AutoAccept")
    );

    // Folder permissions: the default entries, roles, individual rights and the errors.
    let fp = l.ok("Get-MailboxFolderPermission Ann:\\Calendar").await;
    assert_eq!(
        fp,
        "\nFolderName User      AccessRights      \n---------- ----      ------------      \nCalendar   Default   {AvailabilityOnly}\nCalendar   Anonymous {None}            \n\n"
    );
    let added = l
        .ok("Add-MailboxFolderPermission Ann:\\Calendar -User Boss -AccessRights Reviewer")
        .await;
    assert!(added.contains("Calendar   Boss {Reviewer}"), "{added}");
    assert_eq!(
        l.err("Add-MailboxFolderPermission Ann:\\Calendar -User Boss -AccessRights Editor")
            .await,
        "An existing permission entry was found for user: Boss."
    );
    l.ok(
        "Set-MailboxFolderPermission Ann:\\Calendar -User Boss -AccessRights ReadItems,CreateItems",
    )
    .await;
    assert!(
        l.ok("Get-MailboxFolderPermission Ann:\\Calendar -User Boss")
            .await
            .contains("{ReadItems, CreateItems}")
    );
    assert_eq!(
        l.err("Add-MailboxFolderPermission Ann:\\Calendar -User nosuch -AccessRights Editor")
            .await,
        "The user \"nosuch\" is either not valid SMTP address, or there is no matching information."
    );
    assert!(
        l.err("Add-MailboxFolderPermission Ann:\\Calendar -User Boss -AccessRights Bogus")
            .await
            .ends_with("Error: \"Requested value 'Bogus' was not found.\"\"")
    );
    assert_eq!(
        l.err("Get-MailboxFolderPermission Ann:\\Nofolder").await,
        "The operation couldn't be performed because 'Ann:\\Nofolder' couldn't be found."
    );
    assert_eq!(
        l.err("Remove-MailboxFolderPermission Ann:\\Inbox -User Boss")
            .await,
        "There is no existing permission entry found for user: Boss."
    );
    l.ok("Remove-MailboxFolderPermission Ann:\\Calendar -User Boss")
        .await;

    // Junk e-mail configuration.
    l.ok("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains spam@x.com,y.org -ContactsTrusted:$true").await;
    let j = l.ok("Get-MailboxJunkEmailConfiguration Ann --fl Enabled,ContactsTrusted,BlockedSendersAndDomains").await;
    assert!(
        j.contains("Enabled                  : True")
            && j.contains("ContactsTrusted          : True")
            && j.contains("{spam@x.com, y.org}"),
        "{j}"
    );
    l.ok("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains @{Remove='y.org'}")
        .await;
    assert!(
        l.ok("Get-MailboxJunkEmailConfiguration Ann --fl BlockedSendersAndDomains")
            .await
            .contains("{spam@x.com}")
    );
}

#[tokio::test]
async fn public_folders_and_client_permissions() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-PublicFolder -Name Company").await;
    l.ok("New-PublicFolder -Name Sales -Path \\Company").await;
    assert_eq!(
        l.err("New-PublicFolder -Name Company").await,
        "The object already exists."
    );
    assert_eq!(
        l.err("Get-PublicFolder \\Nope").await,
        "Couldn't find public folder \"\\Nope\". Please make sure you typed the name correctly."
    );
    let all = l.ok("Get-PublicFolder \\ -Recurse").await;
    assert!(all.contains("Sales") && all.contains("\\Company"), "{all}");
    l.ok("Enable-MailPublicFolder \\Company\\Sales").await;
    assert!(
        l.ok("Get-MailPublicFolder")
            .await
            .contains("sales@contoso.com")
    );
    assert_eq!(
        l.err("Remove-PublicFolder \\Company").await,
        "The folder '\\Company' has subfolders, so it cannot be deleted."
    );
    assert_eq!(
        l.err("Remove-PublicFolder \\Company -Recurse").await,
        "The public folder is mail enabled. Please disable it for mail before removing the public folder."
    );
    l.ok("Add-PublicFolderClientPermission \\Company -User Ann -AccessRights Editor")
        .await;
    assert_eq!(
        l.err("Add-PublicFolderClientPermission \\Company -User Ann -AccessRights Reviewer")
            .await,
        "An existing permission entry was found for user: Ann."
    );
    assert_eq!(
        l.err("Add-PublicFolderClientPermission \\Company -User nosuch -AccessRights Reviewer")
            .await,
        "Public folder user \"nosuch\" doesn't exist. A valid public folder user should be a mail-enabled user, mailbox, or distribution group."
    );
    let perms = l.ok("Get-PublicFolderClientPermission \\Company").await;
    assert!(
        perms.contains("Default") && perms.contains("{Author}") && perms.contains("{Editor}"),
        "{perms}"
    );
    l.ok("Remove-PublicFolderClientPermission \\Company -User Ann")
        .await;
    l.ok("Disable-MailPublicFolder \\Company\\Sales").await;
    l.ok("Remove-PublicFolder \\Company -Recurse").await;
    assert!(
        !l.ok("Get-PublicFolder \\ -Recurse")
            .await
            .contains("Company")
    );
}

#[tokio::test]
async fn set_public_folder_limits() {
    let l = lab().await;
    l.ok("New-PublicFolder -Name Company").await;
    assert_eq!(
        l.err("Set-PublicFolder \\ -AgeLimit 5").await,
        "Modification of the root folder '\\' is not allowed."
    );
    for (line, want) in [
        // The lab's binding answers.
        ("-AgeLimit 0", "Cannot bind parameter 'AgeLimit' to the target. Exception setting \"AgeLimit\": \"The property, (00:00:00), is out of range. The valid range is from 1.00:00:00 to 24855.00:00:00.\""),
        ("-AgeLimit 1.12:00:00", "Cannot bind parameter 'AgeLimit' to the target. Exception setting \"AgeLimit\": \"The property value must be an integer multiple of the unit '1.00:00:00'. The current value is '1.12:00:00'.\""),
        ("-RetainDeletedItemsFor 24856.00:00:00", "Cannot bind parameter 'RetainDeletedItemsFor' to the target. Exception setting \"RetainDeletedItemsFor\": \"The property, (24856.00:00:00), is out of range. The valid range is from 00:00:00 to 24855.00:00:00.\""),
        ("-ProhibitPostQuota 0", "Cannot bind parameter 'ProhibitPostQuota' to the target. Exception setting \"ProhibitPostQuota\": \"The property, (0 B (0 bytes)), is out of range. The valid range is from 1 KB (1,024 bytes) to 2 TB (2,199,023,254,528 bytes).\""),
        ("-MaxItemSize 3GB", "Cannot bind parameter 'MaxItemSize' to the target. Exception setting \"MaxItemSize\": \"The property, (3 GB (3,221,225,472 bytes)), is out of range. The valid range is from 0 B (0 bytes) to 2 GB (2,147,482,624 bytes).\""),
    ] {
        assert_eq!(l.err(&format!("Set-PublicFolder \\Company {line}")).await, want);
    }
    assert_eq!(
        l.err("Set-PublicFolder \\Company -ProhibitPostQuota 1MB -IssueWarningQuota 2MB").await,
        "The value of property 'IssueWarningQuota' must be less than or equal to that of property 'ProhibitPostQuota'. IssueWarningQuota: '2 MB (2,097,152 bytes)', ProhibitPostQuota: '1 MB (1,048,576 bytes)'."
    );
    l.ok("Set-PublicFolder \\Company -ProhibitPostQuota 1MB -MaxItemSize 10MB -AgeLimit 7 -RetainDeletedItemsFor 3 -PerUserReadStateEnabled $false").await;
    // A new subfolder takes the quota, the size limit, the retention and the read state, not the age limit.
    l.ok("New-PublicFolder -Name Sub -Path \\Company").await;
    let sub = l.ok("Get-PublicFolder \\Company\\Sub --fl AgeLimit,RetainDeletedItemsFor,ProhibitPostQuota,MaxItemSize,PerUserReadStateEnabled").await;
    for want in ["1 MB (1,048,576 bytes)", "10 MB (10,485,760 bytes)", "3.00:00:00"] {
        assert!(sub.contains(want), "{sub}");
    }
    assert!(!sub.contains("7.00:00:00"), "{sub}");
    l.ok("Set-PublicFolder \\Company -ProhibitPostQuota unlimited -AgeLimit $null").await;
    let c = l.ok("Get-PublicFolder \\Company --fl AgeLimit,RetainDeletedItemsFor,ProhibitPostQuota,MaxItemSize,PerUserReadStateEnabled").await;
    assert!(c.contains("Unlimited") && !c.contains("7.00:00:00") && c.contains("False"), "{c}");
}

#[tokio::test]
async fn recipients_types_sizes_and_remove() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Room -Name R1").await;
    l.ok("New-Mailbox -Equipment -Name E1").await;
    l.ok("New-MailContact -Name Ext -ExternalEmailAddress ext@example.org")
        .await;
    l.ok("New-DistributionGroup -Name Dl").await;
    let rt = |q: &str| q.to_owned();
    let all = l.ok(&rt("Get-Recipient")).await;
    for s in [
        "Ann  UserMailbox",
        "R1   UserMailbox",
        "E1   UserMailbox",
        "Ext  MailContact",
        "Dl   MailUniversalDistributionGroup",
    ] {
        assert!(all.contains(s), "{s}\n{all}");
    }
    let rooms = l
        .ok("Get-Recipient -RecipientTypeDetails RoomMailbox")
        .await;
    assert!(
        rooms.contains("R1") && !rooms.contains("Ann") && !rooms.contains("E1"),
        "{rooms}"
    );
    assert!(
        l.ok("Get-Mailbox -RecipientTypeDetails EquipmentMailbox")
            .await
            .contains("E1")
    );
    let (o, w) = l.try_run("Get-Recipient -ResultSize 2").await.unwrap();
    assert_eq!(
        o.lines()
            .filter(|x| x.contains("Mailbox") || x.contains("Contact") || x.contains("Group"))
            .count(),
        2
    );
    assert_eq!(
        w,
        "WARNING: There are more results available than are currently displayed. To view them, increase the value for the ResultSize parameter.\n"
    );
    assert_eq!(
        l.try_run("Get-Recipient -ResultSize Unlimited")
            .await
            .unwrap()
            .1,
        ""
    );
    // Remove.
    l.ok("Remove-Mailbox R1").await;
    l.ok("Remove-MailContact Ext").await;
    l.ok("Remove-DistributionGroup Dl").await;
    assert_eq!(
        l.err("Get-Mailbox R1").await,
        "The operation couldn't be performed because object 'R1' couldn't be found on 'dc1.contoso.com'."
    );
    // Set-Mailbox: rename, addresses, hidden.
    l.ok("Set-Mailbox Ann -Alias ann.a -DisplayName 'Ann Alpha' -PrimarySmtpAddress ann.alpha@contoso.com -HiddenFromAddressListsEnabled:$true -CustomAttribute1 x -Office HQ").await;
    let m = l.ok("Get-Mailbox Ann --fl Alias,DisplayName,PrimarySmtpAddress,EmailAddresses,HiddenFromAddressListsEnabled,CustomAttribute1,Office").await;
    let m = sq(&m);
    assert!(
        m.contains("PrimarySmtpAddress : ann.alpha@contoso.com")
            && m.contains("{SMTP:ann.alpha@contoso.com, smtp:ann@contoso.com}"),
        "{m}"
    );
    assert!(
        m.contains("HiddenFromAddressListsEnabled : True")
            && m.contains("CustomAttribute1 : x")
            && m.contains("Office : HQ"),
        "{m}"
    );
    l.ok("Set-Mailbox Ann -EmailAddresses @{Add='smtp:extra@contoso.com'}")
        .await;
    assert!(
        l.ok("Get-Mailbox Ann --fl EmailAddresses")
            .await
            .contains("smtp:extra@contoso.com")
    );
    assert!(
        l.err("Get-Command-Nope")
            .await
            .starts_with("The term 'Get-Command-Nope' is not recognized")
    );
}

#[tokio::test]
async fn quota_parameters_defaults_validation_and_statistics() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -Password pw -UserPrincipalName ann@contoso.com")
        .await;

    // A new mailbox uses the database defaults; its own values read Unlimited (live: Get-Mailbox on 15.2.2562.57).
    let o = sq(&l.ok("Get-Mailbox ann --fl UseDatabaseQuotaDefaults,IssueWarningQuota,ProhibitSendQuota,RecoverableItemsQuota,RetainDeletedItemsFor").await);
    assert_eq!(
        o,
        "UseDatabaseQuotaDefaults : True IssueWarningQuota : Unlimited ProhibitSendQuota : Unlimited \
         RecoverableItemsQuota : 30 GB (32,212,254,720 bytes) RetainDeletedItemsFor : 14.00:00:00"
    );
    let db = sq(&l.ok("Get-MailboxDatabase --fl IssueWarningQuota,ProhibitSendQuota,ProhibitSendReceiveQuota,DeletedItemRetention,MailboxRetention").await);
    assert_eq!(
        db,
        "IssueWarningQuota : 1.899 GB (2,039,480,320 bytes) ProhibitSendQuota : 2 GB (2,147,483,648 bytes) \
         ProhibitSendReceiveQuota : 2.3 GB (2,469,396,480 bytes) DeletedItemRetention : 14.00:00:00 MailboxRetention : 30.00:00:00"
    );

    // Limits set while the defaults apply do not count: Exchange says so.
    let w = l.warn("Set-Mailbox ann -IssueWarningQuota 50MB -ProhibitSendQuota 100MB -ProhibitSendReceiveQuota 150MB").await;
    assert!(
        w.contains(
            "Please update UseDatabaseQuotaDefaults to false in order for mailbox quotas to apply."
        ),
        "{w}"
    );
    let id = l.id("ann@contoso.com").await;
    assert_eq!(
        l.store.effective_quotas(id).await.unwrap().prohibit_send,
        ex_store::Limit::bytes(2_147_483_648)
    );
    assert!(
        sq(&l.ok("Get-Mailbox ann --ft Name,ProhibitSendQuota").await)
            .contains("100 MB (104,857,600 bytes)")
    );
    l.ok("Set-Mailbox ann -UseDatabaseQuotaDefaults $false")
        .await;
    assert_eq!(
        l.store.effective_quotas(id).await.unwrap().prohibit_send,
        ex_store::Limit::bytes(104_857_600)
    );

    // The order is checked while the mailbox's own values apply (texts of Database.ValidateAscendingQuotas).
    let e = l.err("Set-Mailbox ann -IssueWarningQuota 2GB -ProhibitSendQuota 1GB -ProhibitSendReceiveQuota Unlimited").await;
    assert_eq!(
        e,
        "The value of property 'IssueWarningQuota' must be less than or equal to that of property 'ProhibitSendQuota'. \
         IssueWarningQuota: '2 GB (2,147,483,648 bytes)', ProhibitSendQuota: '1 GB (1,073,741,824 bytes)'."
    );
    l.ok("Set-Mailbox ann -IssueWarningQuota 50MB -ProhibitSendQuota 100MB -ProhibitSendReceiveQuota 150MB").await;
    let e = l
        .err("Set-Mailbox ann -ProhibitSendReceiveQuota 50MB")
        .await;
    assert!(e.contains("'ProhibitSendReceiveQuota' must be greater than or equal to that of property 'ProhibitSendQuota'"), "{e}");
    let e = l
        .err("Set-Mailbox ann -RecoverableItemsQuota 4MB -RecoverableItemsWarningQuota 5MB")
        .await;
    assert!(e.contains("RecoverableItemsWarningQuota: '5 MB (5,242,880 bytes)', RecoverableItemsQuota: '4 MB (4,194,304 bytes)'."), "{e}");
    assert!(e.contains("'RecoverableItemsQuota' must be greater than or equal to that of property 'CalendarLoggingQuota'"), "{e}");
    assert!(
        l.err("Set-Mailbox ann -IssueWarningQuota 12parsecs")
            .await
            .contains("isn't correctly formatted")
    );
    assert!(l.err("Set-Mailbox ann -IssueWarningQuota 3TB").await.contains("is out of range. The valid range is from 0 B (0 bytes) to 2 TB (2,199,023,254,528 bytes)."));
    l.ok("Set-Mailbox ann -ProhibitSendQuota Unlimited -ProhibitSendReceiveQuota Unlimited")
        .await;

    // Retention: an own value is kept but only shown and applied once UseDatabaseRetentionDefaults is false.
    l.ok("Set-Mailbox ann -RetainDeletedItemsFor 20.00:00:00")
        .await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl RetainDeletedItemsFor").await).contains("14.00:00:00"));
    l.ok("Set-Mailbox ann -UseDatabaseRetentionDefaults $false")
        .await;
    assert!(sq(&l.ok("Get-Mailbox ann --fl RetainDeletedItemsFor").await).contains("20.00:00:00"));
    assert_eq!(
        l.store.deleted_item_retention(id).await.unwrap().as_secs(),
        20 * 86_400
    );
    assert!(
        l.err("Set-Mailbox ann -RetainDeletedItemsFor 0.00:00:00.5")
            .await
            .contains("integer multiple of the unit '00:00:01'")
    );
    assert!(
        l.err("Set-Mailbox ann -RetainDeletedItemsFor abc")
            .await
            .contains("String was not recognized as a valid TimeSpan.")
    );

    // Database defaults.
    l.ok("Set-MailboxDatabase 'Mailbox Database' -ProhibitSendQuota 2.2GB -DeletedItemRetention 7.00:00:00").await;
    assert!(
        sq(&l
            .ok("Get-MailboxDatabase --fl ProhibitSendQuota,DeletedItemRetention")
            .await)
        .contains("2.2 GB (2,362,232,012 bytes) DeletedItemRetention : 7.00:00:00")
    );
    assert!(
        l.err("Set-MailboxDatabase 'Mailbox Database' -IssueWarningQuota 4GB")
            .await
            .contains("must be less than or equal to that of property 'ProhibitSendQuota'")
    );

    // Statistics: sizes the way Exchange prints them, the limit status once a limit is reached.
    let inbox = l
        .store
        .folder_by_role(id, ex_store::FolderRole::Inbox)
        .await
        .unwrap();
    let msg = format!("Subject: x\r\n\r\n{}\r\n", "y".repeat(2000));
    for _ in 0..3 {
        l.store
            .append_message(
                id,
                inbox.id,
                msg.as_bytes(),
                ex_store::Flags::default(),
                &[],
                None,
            )
            .await
            .unwrap();
    }
    let s = l.ok("Get-MailboxStatistics ann --fl ItemCount,TotalItemSize,StorageLimitStatus,DeletedItemCount").await;
    assert!(
        sq(&s).starts_with("ItemCount : 3 TotalItemSize : 5.9"),
        "{s}"
    );
    l.ok("Set-Mailbox ann -IssueWarningQuota 1KB").await;
    // The store never sets PidTagStorageLimitInformation: the column is empty above every limit, as on the lab.
    let blank = |t: String| sq(&t).trim() == "StorageLimitStatus :";
    assert!(blank(l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus").await));
    // Per-mailbox limits (UseDatabaseQuotaDefaults is false): each status in turn, the size must be strictly greater.
    let status = |t: String| sq(&t);
    l.ok("Set-Mailbox ann -ProhibitSendQuota 2KB -ProhibitSendReceiveQuota 100KB")
        .await;
    let o = status(
        l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus")
            .await,
    );
    assert_eq!(o.trim(), "StorageLimitStatus :");
    l.ok("Set-Mailbox ann -ProhibitSendQuota 1KB -ProhibitSendReceiveQuota 1KB -IssueWarningQuota 1KB").await;
    assert!(blank(l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus").await));
    // Below every limit, and with every limit unlimited, the lab prints nothing.
    l.ok("Set-Mailbox ann -IssueWarningQuota 1GB -ProhibitSendQuota 2GB -ProhibitSendReceiveQuota 3GB").await;
    assert_eq!(
        status(
            l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus")
                .await
        )
        .trim(),
        "StorageLimitStatus :"
    );
    l.ok("Set-Mailbox ann -IssueWarningQuota Unlimited -ProhibitSendQuota Unlimited -ProhibitSendReceiveQuota Unlimited").await;
    assert_eq!(
        status(
            l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus")
                .await
        )
        .trim(),
        "StorageLimitStatus :"
    );
    // Database defaults apply again once the mailbox uses them; its own values are ignored.
    l.ok("Set-Mailbox ann -IssueWarningQuota 1KB -ProhibitSendQuota 2KB -ProhibitSendReceiveQuota 3KB").await;
    l.ok("Set-Mailbox ann -UseDatabaseQuotaDefaults $true")
        .await;
    assert_eq!(
        status(
            l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus")
                .await
        )
        .trim(),
        "StorageLimitStatus :"
    );
    l.ok("Set-MailboxDatabase 'Mailbox Database' -IssueWarningQuota 1KB -ProhibitSendQuota 2KB -ProhibitSendReceiveQuota 1GB").await;
    assert!(blank(l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus").await));
    l.ok("Set-MailboxDatabase 'Mailbox Database' -IssueWarningQuota Unlimited -ProhibitSendQuota Unlimited -ProhibitSendReceiveQuota Unlimited").await;
    assert_eq!(
        status(
            l.ok("Get-MailboxStatistics ann --fl StorageLimitStatus")
                .await
        )
        .trim(),
        "StorageLimitStatus :"
    );
    let d = status(l.ok("Get-MailboxStatistics ann --fl DatabaseName,DatabaseIssueWarningQuota,DatabaseProhibitSendQuota,DatabaseProhibitSendReceiveQuota").await);
    assert!(
        d.contains("DatabaseName : Mailbox Database")
            && d.contains("DatabaseProhibitSendQuota : Unlimited"),
        "{d}"
    );
    l.ok("Set-Mailbox ann -UseDatabaseQuotaDefaults $false -IssueWarningQuota 1KB")
        .await;
    let m = l.store.items(id, inbox.id).await.unwrap()[0].id;
    l.store.delete_item(id, m).await.unwrap();
    let f = l
        .ok("Get-MailboxFolderStatistics ann -FolderScope RecoverableItems --ft")
        .await;
    assert!(
        f.contains("Recoverable Items")
            && f.contains("/Deletions")
            && f.contains("RecoverableItemsDeletions")
            && f.contains("Purges")
            && f.contains("Versions"),
        "{f}"
    );
    assert!(
        sq(&l
            .ok("Get-MailboxStatistics ann --fl DeletedItemCount")
            .await)
        .contains("DeletedItemCount : 1")
    );
}

/// Output with the column padding of `Format-List` removed (`Key : value`).
fn norm(out: String) -> String {
    out.lines()
        .map(|l| {
            l.split_once(':').map_or(l.to_owned(), |(k, v)| {
                format!("{} :{}", k.trim_end(), v.trim_end_matches(' '))
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn queue_entry(
    lab: &Lab,
    id: &str,
    domain: &str,
    rcpt: &str,
    queue: Option<(&str, &str, Option<&str>)>,
    extra: &str,
) {
    let dir = lab.data().join("queue");
    std::fs::create_dir_all(&dir).unwrap();
    let q = match queue {
        Some((t, n, c)) => format!(
            "{{\"delivery_type\":\"{t}\",\"next_hop\":\"{n}\",\"connector\":{}}}",
            c.map_or("null".into(), |c| format!("\"{c}\""))
        ),
        None => "null".into(),
    };
    let json = format!(
        "{{\"id\":\"{id}\",\"sender\":\"alice@contoso.com\",\"account_id\":null,\"domain\":\"{domain}\",\"rcpts\":[\"{rcpt}\"],\"created\":1790000000,\"attempts\":0,\"next_attempt\":0,\"last_error\":null,\"queue\":{q}{extra}}}"
    );
    std::fs::write(dir.join(format!("{id}.json")), json).unwrap();
    std::fs::write(dir.join(format!("{id}.eml")), "From: alice@contoso.com\r\nSubject: Quarterly numbers\r\nMessage-ID: <m1@contoso.com>\r\n\r\nbody\r\n").unwrap();
}

#[tokio::test]
async fn get_queue_groups_the_queued_messages_by_next_hop() {
    let l = lab().await;
    assert_eq!(l.ok("Get-Queue").await.trim(), "");
    queue_entry(
        &l,
        "aaaa0001",
        "gmail.com",
        "x@gmail.com",
        Some(("SmartHostConnectorDelivery", "[198.51.100.13]", Some("Gateway"))),
        ",\"attempts\":2,\"next_attempt\":99999999999999,\"last_error\":\"450 4.7.25 Client host rejected: cannot find your hostname\"",
    );
    queue_entry(
        &l,
        "aaaa0002",
        "gmail.com",
        "y@gmail.com",
        Some(("SmartHostConnectorDelivery", "[198.51.100.13]", Some("Gateway"))),
        "",
    );
    queue_entry(
        &l,
        "bbbb0001",
        "nowhere.test",
        "z@nowhere.test",
        Some(("Unreachable", "Unreachable Domain", None)),
        "",
    );
    let out = norm(l.ok("Get-Queue --fl Identity,DeliveryType,NextHopDomain,Status,MessageCount,LastError,RetryCount").await);
    assert!(
        out.contains("NextHopDomain : [198.51.100.13]")
            && out.contains("DeliveryType : SmartHostConnectorDelivery"),
        "{out}"
    );
    assert!(
        out.contains("MessageCount : 2")
            && out.contains("Status : Retry")
            && out.contains("RetryCount : 2"),
        "{out}"
    );
    assert!(
        out.contains("LastError : 450 4.7.25 Client host rejected: cannot find your hostname"),
        "{out}"
    );
    assert!(
        out.contains("NextHopDomain : Unreachable Domain") && out.contains("Status : Ready"),
        "{out}"
    );
    let one = norm(
        l.ok("Get-Queue -Filter \"NextHopDomain -like 'Unreach*'\" --fl NextHopDomain")
            .await,
    );
    assert!(
        one.contains("Unreachable Domain") && !one.contains("198.51.100.13"),
        "{one}"
    );
    assert!(
        l.err("Get-Queue nosuchqueue")
            .await
            .contains("The object with identity nosuchqueue wasn't found.")
    );
}

#[tokio::test]
async fn messages_can_be_listed_suspended_resumed_retried_and_removed() {
    let l = lab().await;
    queue_entry(
        &l,
        "cccc0001",
        "gmail.com",
        "x@gmail.com",
        Some(("SmartHostConnectorDelivery", "[198.51.100.13]", Some("Gateway"))),
        ",\"attempts\":1,\"next_attempt\":99999999999999",
    );
    let out = norm(
        l.ok("Get-Message -Queue [198.51.100.13] --fl Identity,FromAddress,Status,Subject,RetryCount")
            .await,
    );
    assert!(
        out.contains("FromAddress : alice@contoso.com")
            && out.contains("Status : Retry")
            && out.contains("Subject : Quarterly numbers"),
        "{out}"
    );
    let id = out
        .lines()
        .find_map(|x| x.strip_prefix("Identity : "))
        .unwrap()
        .trim()
        .to_owned();
    // Retry-Queue: the transport tries again at its next scan.
    l.ok("Retry-Queue [198.51.100.13]").await;
    let json = || std::fs::read_to_string(l.data().join("queue/cccc0001.json")).unwrap();
    assert!(json().contains("\"next_attempt\":0"), "{}", json());
    // Resume needs a suspended message.
    assert!(
        l.err(&format!("Resume-Message {id}"))
            .await
            .contains("You must suspend the message first.")
    );
    l.ok(&format!("Suspend-Message {id}")).await;
    assert!(json().contains("\"suspended\":true"));
    assert!(norm(l.ok("Get-Message --fl Status").await).contains("Status : Suspended"));
    l.ok(&format!("Resume-Message {id}")).await;
    assert!(json().contains("\"suspended\":false"));
    // Remove-Message -WithNDR $false deletes it; the default asks the transport to report it.
    l.ok(&format!("Remove-Message {id} -WithNDR $true")).await;
    assert!(json().contains("\"remove_with_ndr\":true"));
    l.ok(&format!("Remove-Message {id} -WithNDR $false")).await;
    assert!(
        !l.data().join("queue/cccc0001.json").exists()
            && !l.data().join("queue/cccc0001.eml").exists()
    );
    assert!(
        l.err(&format!("Suspend-Message {id}"))
            .await
            .contains("wasn't found")
    );
    assert!(l.err("Suspend-Message").await.contains("Identity"));
}

#[tokio::test]
async fn get_message_tracking_log_filters_the_recorded_events() {
    use ex_directory::transport::tracking::{Event, Log};
    let l = lab().await;
    assert_eq!(l.ok("Get-MessageTrackingLog").await.trim(), "");
    let log = Log::new(Log::default_dir(l.data()));
    let mut e = Event::new("RECEIVE", "SMTP");
    (e.sender, e.recipients, e.message_subject) = (
        "alice@contoso.com".into(),
        vec!["bob@contoso.com".into()],
        "Quarterly numbers".into(),
    );
    log.record(&e);
    let mut e = Event::new("SEND", "SMTP");
    (e.sender, e.recipients, e.message_subject) = (
        "alice@contoso.com".into(),
        vec!["x@gmail.com".into()],
        "Quarterly numbers".into(),
    );
    log.record(&e);
    let mut e = Event::new("RECEIVE", "SMTP");
    (e.sender, e.recipients, e.message_subject) = (
        "carol@contoso.com".into(),
        vec!["bob@contoso.com".into()],
        "Lunch".into(),
    );
    log.record(&e);
    let n = |out: &str| out.lines().filter(|x| x.starts_with("EventId")).count();
    assert_eq!(
        n(&norm(l.ok("Get-MessageTrackingLog --fl EventId").await)),
        3
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -EventId SEND --fl EventId")
                .await
        )),
        1
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -Sender alice@contoso.com --fl EventId")
                .await
        )),
        2
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -Recipients x@gmail.com,nobody@x.test --fl EventId")
                .await
        )),
        1
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -MessageSubject quarterly --fl EventId")
                .await
        )),
        2
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -Start 2999-01-01 --fl EventId")
                .await
        )),
        0
    );
    assert_eq!(
        n(&norm(
            l.ok("Get-MessageTrackingLog -End 2999-01-01 -ResultSize 2 --fl EventId")
                .await
        )),
        2
    );
    assert!(
        l.err("Get-MessageTrackingLog -Start yesterdayish")
            .await
            .contains("System.DateTime")
    );
}

#[tokio::test]
async fn offline_address_book_cmdlets_follow_get_and_update_offline_address_book() {
    let l = lab().await;
    // The default view of OfflineAddressBookPresentationObject (Name, Versions, AddressLists).
    let out = l.ok("Get-OfflineAddressBook").await;
    assert!(
        out.contains("Default Offline Address Book")
            && out.contains("{Version4}")
            && out.contains("{\\Default Global Address List}"),
        "{out}"
    );
    let o = sq(&l
        .ok("Get-OfflineAddressBook '\\Default Offline Address Book' --fl")
        .await);
    for want in [
        "IsDefault : True",
        "GlobalWebDistributionEnabled : False",
        "WebDistributionEnabled : True",
        "DiffRetentionPeriod : 30",
        "HttpHomeMdbLastProcessedBucket : 1000",
        "ObjectCategory : contoso.com/Configuration/Schema/ms-Exch-OAB",
        "VirtualDirectories : {DC1\\OAB (Default Web Site), DC1\\OAB (Exchange Back End)}",
        "ShadowMailboxDistributionEnabled : False",
        "PublicFolderDistributionEnabled : False",
        "MaxStringPropertySize : 3400",
        "Identity : \\Default Offline Address Book",
        "Schedule : {Sun.5:00 AM-Sun.5:15 AM,",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    let guid = l.store.oab_guid().await.unwrap().to_string();
    assert!(o.contains(&format!("Guid : {guid}")), "{o}");
    assert!(
        l.try_run(&format!("Get-OfflineAddressBook {guid}"))
            .await
            .is_ok()
    );
    assert_eq!(l.ok("Get-OfflineAddressBook -Server dc1").await, "");
    assert_eq!(
        l.err("Get-OfflineAddressBook -Server other").await,
        "Exchange server \"other\" was not found. Please make sure you typed the name correctly."
    );
    assert_eq!(
        l.err("Get-OfflineAddressBook Nope").await,
        "The operation couldn't be performed because object 'Nope' couldn't be found on 'dc1.contoso.com'."
    );
    // Update: an unknown identity fails, a known one marks the files for regeneration.
    assert_eq!(
        l.err("Update-OfflineAddressBook Nope").await,
        "The operation couldn't be performed because object 'Nope' couldn't be found on 'dc1.contoso.com'."
    );
    assert_eq!(
        l.err("Update-OfflineAddressBook").await,
        "Cannot process command because of one or more missing mandatory parameters: Identity."
    );
    let before = l.store.oab_regenerations().await.unwrap();
    assert_eq!(
        l.ok("Update-OfflineAddressBook '\\Default Offline Address Book' -Force")
            .await,
        ""
    );
    assert_eq!(l.store.oab_regenerations().await.unwrap(), before + 1);
    // What the generator recorded shows up.
    l.store.oab_record_generation(7).await.unwrap();
    assert!(sq(&l.ok("Get-OfflineAddressBook --fl").await).contains("LastNumberOfRecords : 7"));
}

#[tokio::test]
async fn display_name_and_name_are_independent() {
    let l = lab().await;
    // An account created outside the shell has no stored Name: Name falls back to the display name until pinned.
    let acc = l
        .store
        .create_account("test2@contoso.com", "Test Two", None)
        .await
        .unwrap();
    l.ok("Set-Mailbox -Identity test2 -DisplayName 'Test Two Diff'")
        .await;
    let o = sq(&l.ok("Get-Mailbox test2 --fl").await);
    assert!(o.contains("Name : Test Two"), "{o}");
    assert!(o.contains("DisplayName : Test Two Diff"), "{o}");
    assert_eq!(
        l.store.account(acc.id).await.unwrap().display_name,
        "Test Two Diff"
    );
    l.ok("Set-Mailbox test2 -Name Renamed").await;
    let o = sq(&l.ok("Get-Mailbox Renamed --fl").await);
    assert!(
        o.contains("Name : Renamed") && o.contains("DisplayName : Test Two Diff"),
        "{o}"
    );
    l.ok("New-Mailbox -Name 'Alice A' -UserPrincipalName alice@contoso.com -Password secret1 -DisplayName 'Alice Display'").await;
    l.ok("Set-User 'Alice A' -DisplayName 'Alice Two'").await;
    let o = sq(&l.ok("Get-Recipient 'Alice A' --fl").await);
    assert!(
        o.contains("Name : Alice A") && o.contains("DisplayName : Alice Two"),
        "{o}"
    );
}

// ---- modern authentication: Auth servers, authentication policies, organization config

/// An OpenID Connect issuer on 127.0.0.1 (discovery document and JWKS); returns its base URL.
async fn fake_issuer(guid: &str) -> String {
    fake_issuer_with(
        guid,
        r#"{"keys":[{"kty":"RSA","use":"sig","kid":"k1","n":"sXch","e":"AQAB"}]}"#.to_owned(),
    )
    .await
}

async fn fake_issuer_with(guid: &str, keys: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let cfg = format!(
        r#"{{"issuer":"{base}/{guid}/","token_endpoint":"{base}/token","authorization_endpoint":"{base}/authorize","jwks_uri":"{base}/keys"}}"#
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let (cfg, keys) = (cfg.clone(), keys.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = if req.starts_with("GET /keys") {
                    keys
                } else {
                    cfg
                };
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    base
}

#[tokio::test]
async fn auth_server_is_created_from_openid_metadata() {
    let l = lab().await;
    let guid = "72f988bf-86f1-41af-91ab-2d7cd011db47";
    let base = fake_issuer(guid).await;
    let url = format!("{base}/.well-known/openid-configuration");
    let out = l
        .ok(&format!(
            "New-AuthServer -Name idp -Type AzureAD -AuthMetadataUrl {url}"
        ))
        .await;
    assert!(
        sq(&out).contains(&format!("idp {base}/{guid}/ {guid} {base}/token True")),
        "{out}"
    );
    let o = sq(&l.ok("Get-AuthServer idp --fl").await);
    assert!(
        o.contains("Type : AzureAD")
            && o.contains(&format!("AuthorizationEndpoint : {base}/authorize")),
        "{o}"
    );
    assert_eq!(l.store.auth_servers().await.unwrap()[0].rsa_keys.len(), 1);
    let e = l
        .err(&format!(
            "New-AuthServer -Name idp2 -Type AzureAD -AuthMetadataUrl {url}"
        ))
        .await;
    assert_eq!(
        e,
        "Found existing Auth Server \"idp\" with duplicate properties."
    );
    let e = l
        .err(&format!(
            "New-AuthServer -Name idp -Type AzureAD -AuthMetadataUrl {url}"
        ))
        .await;
    assert!(e.ends_with("already exists."), "{e}");
    l.ok("Set-AuthServer idp -Enabled $false -DomainName contoso.com")
        .await;
    let o = sq(&l.ok("Get-AuthServer idp --fl").await);
    assert!(
        o.contains("Enabled : False") && o.contains("DomainName : {contoso.com}"),
        "{o}"
    );
    let w = l.warn("Set-AuthServer idp -RefreshAuthMetadata").await;
    assert!(
        w.contains("is not over the recommended secure https channel"),
        "{w}"
    );
    assert_eq!(
        l.err("Set-AuthServer idp -AppSecret x").await,
        "The specified properties do not apply to this Auth Server configuration."
    );
    l.ok("Remove-AuthServer idp").await;
    assert!(
        l.err("Get-AuthServer idp")
            .await
            .contains("couldn't be found")
    );
    assert!(l.store.auth_servers().await.unwrap().is_empty());
}

#[tokio::test]
async fn auth_server_validation_matches_exchange() {
    let l = lab().await;
    assert_eq!(
        l.err("New-AuthServer -Name x -AuthMetadataUrl notaurl")
            .await,
        "The specified metadata url 'notaurl' is invalid."
    );
    assert_eq!(
        l.err("New-AuthServer -Name x -Type Facebook -AuthMetadataUrl http://127.0.0.1:1/m")
            .await,
        "The specified type for the Auth Server is invalid."
    );
    let e = l
        .err("New-AuthServer -Name x -AuthMetadataUrl http://127.0.0.1:1/metadata/json/1")
        .await;
    assert!(e.starts_with("Cannot acquire auth metadata document from 'http://127.0.0.1:1/metadata/json/1'. Error: "), "{e}");
    let e = l
        .err("New-AuthServer -Name x -AuthMetadataUrl http://idp.example.com/metadata/json/1")
        .await;
    assert!(e.contains("only be downloaded over https"), "{e}");
    let o = l.ok("New-AuthServer -Name fb -Type Facebook -AppSecret s -IssuerIdentifier fbissuer -TokenIssuingEndpoint https://fb/token").await;
    assert!(sq(&o).contains("fb fbissuer"), "{o}");
}

#[tokio::test]
async fn authentication_policies_block_legacy_or_modern_but_not_both() {
    let l = lab().await;
    let o = sq(&l
        .ok("New-AuthenticationPolicy -Name strict -BlockLegacyAuthImap -BlockModernAuthPop")
        .await);
    assert!(
        o.contains("BlockLegacyAuthImap : True")
            && o.contains("BlockModernAuthPop : True")
            && o.contains("BlockLegacyAuthPop : False"),
        "{o}"
    );
    assert_eq!(
        l.store.auth_policies().await.unwrap()[0].flags,
        !4 & !8_388_608
    );
    assert_eq!(
        l.err("New-AuthenticationPolicy -Name bad -BlockLegacyAuthMapi -BlockModernAuthMapi")
            .await,
        "Cannot block both legacy and modern auth for a protocol"
    );
    assert!(
        l.err("New-AuthenticationPolicy -Name STRICT")
            .await
            .ends_with("already exists.")
    );
    assert_eq!(
        l.err("Set-AuthenticationPolicy strict -BlockModernAuthImap")
            .await,
        "Cannot block both legacy and modern auth for a protocol. Please Check the already existing policy using Get-AuthenticationPolicy"
    );
    assert_eq!(
        l.err("Set-AuthenticationPolicy strict -BlockLegacyAuthMapi -BlockModernAuthMapi")
            .await,
        "Cannot block both legacy and modern auth for a protocol."
    );
    l.ok("Set-AuthenticationPolicy strict -BlockLegacyAuthImap:$false -BlockLegacyAuthMapi")
        .await;
    let p = &l.store.auth_policies().await.unwrap()[0];
    assert!(!p.block_legacy("Imap") && p.block_legacy("Mapi") && p.block_modern("Pop"));
    l.ok("Remove-AuthenticationPolicy strict -Force").await;
    assert!(
        l.err("Get-AuthenticationPolicy strict")
            .await
            .contains("couldn't be found")
    );
}

#[tokio::test]
async fn organization_config_and_user_policy_are_stored() {
    let l = lab().await;
    let o = sq(&l.ok("Get-OrganizationConfig --fl").await);
    assert!(o.contains("OAuth2ClientProfileEnabled : False"), "{o}");
    l.ok("New-AuthenticationPolicy -Name p1 -BlockLegacyAuthPop")
        .await;
    assert!(
        l.err("Set-OrganizationConfig -DefaultAuthenticationPolicy nope")
            .await
            .contains("couldn't be found")
    );
    l.ok(
        "Set-OrganizationConfig -OAuth2ClientProfileEnabled $true -DefaultAuthenticationPolicy p1",
    )
    .await;
    let org = l.store.oauth_org().await.unwrap();
    assert!(
        org.oauth2_client_profile_enabled
            && org.default_authentication_policy.as_deref() == Some("p1")
    );
    l.ok("Set-OrganizationConfig -DefaultAuthenticationPolicy $null")
        .await;
    assert_eq!(
        l.store
            .oauth_org()
            .await
            .unwrap()
            .default_authentication_policy,
        None
    );
    l.ok("New-Mailbox -Name 'Alice A' -UserPrincipalName alice@contoso.com -PrimarySmtpAddress alice@contoso.com -Password secret1").await;
    l.ok("Set-User alice@contoso.com -AuthenticationPolicy P1")
        .await;
    let id = l.id("alice@contoso.com").await;
    assert_eq!(
        l.store.user_auth_policy(id).await.unwrap().as_deref(),
        Some("p1")
    );
    assert!(
        sq(&l.ok("Get-User alice@contoso.com --fl").await).contains("AuthenticationPolicy : p1")
    );
    assert!(
        l.err("Set-User alice@contoso.com -AuthenticationPolicy missing")
            .await
            .contains("couldn't be found")
    );
    l.ok("Set-User alice@contoso.com -AuthenticationPolicy $null")
        .await;
    assert_eq!(l.store.user_auth_policy(id).await.unwrap(), None);
}

#[tokio::test]
async fn certificate_limit_counts_certificates_not_keys() {
    let l = lab().await;
    let guid = "72f988bf-86f1-41af-91ab-2d7cd011db47";
    let key = |i: usize| {
        format!(
            r#"{{"kty":"RSA","use":"sig","kid":"k{i}","n":"sXch","e":"AQAB","x5c":["MIIB{i}"]}}"#
        )
    };
    // Six keys carrying both forms: six certificates (and six bare keys), within the limit of 10.
    let six = format!(
        r#"{{"keys":[{}]}}"#,
        (0..6).map(key).collect::<Vec<_>>().join(",")
    );
    let base = fake_issuer_with(guid, six).await;
    l.ok(&format!("New-AuthServer -Name six -Type AzureAD -AuthMetadataUrl {base}/.well-known/openid-configuration")).await;
    let s = &l.store.auth_servers().await.unwrap()[0];
    assert_eq!((s.certificates.len(), s.rsa_keys.len()), (6, 6));
    let guid2 = "11111111-86f1-41af-91ab-2d7cd011db47";
    let eleven = format!(
        r#"{{"keys":[{}]}}"#,
        (0..11).map(key).collect::<Vec<_>>().join(",")
    );
    let base = fake_issuer_with(guid2, eleven).await;
    let e = l.err(&format!("New-AuthServer -Name many -Type AzureAD -AuthMetadataUrl {base}/.well-known/openid-configuration")).await;
    assert_eq!(e, "Too many certificates were specified.");
}

#[tokio::test]
async fn organization_config_adfs_and_activity_timeout() {
    let l = lab().await;
    // Defaults: nothing configured, 6 hours, enabled.
    let o = sq(&l.ok("Get-OrganizationConfig --fl").await);
    assert!(
        o.contains("ActivityBasedAuthenticationTimeoutInterval : 06:00:00"),
        "{o}"
    );
    assert!(
        o.contains("ActivityBasedAuthenticationTimeoutEnabled : True"),
        "{o}"
    );
    assert!(
        o.contains("AdfsIssuer :")
            && o.contains("AdfsAudienceUris : {}")
            && o.contains("AdfsSignCertificateThumbprints : {}"),
        "{o}"
    );
    // AdfsAuthenticationConfig.Validate: every error, in the order audience, trusted issuer, issuer, with the property.
    let e = l
        .err("Set-OrganizationConfig -AdfsEncryptCertificateThumbprint ABCD")
        .await;
    assert_eq!(
        e,
        "The ADFS Authentication Configuration string must contain at least one audience Uri. Property Name: AdfsAudienceUris\n\
         The ADFS Authentication Configuration string must contain at least one trusted issuer. Property Name: AdfsSignCertificateThumbprints\n\
         The value of issuer attribute in ADFS Authentication Configuration string is invalid. Property Name: AdfsIssuer"
    );
    assert!(
        l.store.adfs_config().await.unwrap().is_empty(),
        "a refused change stores nothing"
    );
    let e = l.err("Set-OrganizationConfig -AdfsIssuer notauri").await;
    assert!(
        e.contains("Cannot bind parameter 'AdfsIssuer' to the target.")
            && e.contains("provide a valid URL Absolute."),
        "{e}"
    );
    // A complete configuration; the audiences get their trailing-slash twins, scheme and host are lower-cased.
    l.ok("Set-OrganizationConfig -AdfsIssuer HTTPS://adfs.contoso.com/adfs/ls/ -AdfsAudienceUris https://mail.contoso.com/owa,https://mail.contoso.com/ecp/ -AdfsSignCertificateThumbprints AA11,BB22 -AdfsEncryptCertificateThumbprint CC33").await;
    let c = l.store.adfs_config().await.unwrap();
    assert_eq!(
        c.issuer.as_deref(),
        Some("https://adfs.contoso.com/adfs/ls/")
    );
    assert_eq!(
        c.audience_uris,
        [
            "https://mail.contoso.com/owa",
            "https://mail.contoso.com/owa/",
            "https://mail.contoso.com/ecp/",
            "https://mail.contoso.com/ecp"
        ]
    );
    assert_eq!(c.sign_thumbprints, ["AA11", "BB22"]);
    assert_eq!(c.encrypt_thumbprint.as_deref(), Some("CC33"));
    let o = sq(&l.ok("Get-OrganizationConfig --fl").await);
    assert!(
        o.contains("AdfsIssuer : https://adfs.contoso.com/adfs/ls/"),
        "{o}"
    );
    assert!(
        o.contains("AdfsSignCertificateThumbprints : {AA11, BB22}")
            && o.contains("AdfsEncryptCertificateThumbprint : CC33"),
        "{o}"
    );
    // Removing the encryption certificate is valid; removing the issuer or every signing certificate is not.
    l.ok("Set-OrganizationConfig -AdfsEncryptCertificateThumbprint $null")
        .await;
    assert_eq!(
        l.store.adfs_config().await.unwrap().encrypt_thumbprint,
        None
    );
    assert!(
        l.err("Set-OrganizationConfig -AdfsIssuer $null")
            .await
            .contains("issuer attribute")
    );
    // (`-AdfsSignCertificateThumbprints $null` is not tested: whether PowerShell hands the setter null, which it ignores,
    // or an empty list is not derivable from the code.)
    assert!(
        l.err("Set-OrganizationConfig -AdfsSignCertificateThumbprints @{Remove='AA11','BB22'}")
            .await
            .contains("at least one trusted issuer")
    );
    l.ok("Set-OrganizationConfig -AdfsSignCertificateThumbprints @{Add='DD44';Remove='AA11'}")
        .await;
    assert_eq!(
        l.store.adfs_config().await.unwrap().sign_thumbprints,
        ["BB22", "DD44"]
    );
    // ActivityBasedAuthenticationTimeoutInterval: 5 minutes to 8 hours; `...Enabled` is the inverse of the stored bit.
    l.ok("Set-OrganizationConfig -ActivityBasedAuthenticationTimeoutInterval 01:30:00 -ActivityBasedAuthenticationTimeoutEnabled $false").await;
    assert_eq!(l.store.activity_timeout().await.unwrap(), (true, 5400));
    let o = sq(&l.ok("Get-OrganizationConfig --fl").await);
    assert!(
        o.contains("ActivityBasedAuthenticationTimeoutInterval : 01:30:00")
            && o.contains("ActivityBasedAuthenticationTimeoutEnabled : False"),
        "{o}"
    );
    let e = l
        .err("Set-OrganizationConfig -ActivityBasedAuthenticationTimeoutInterval 00:04:00")
        .await;
    assert!(e.contains("The property, (00:04:00), is out of range. The valid range is from 00:05:00 to 08:00:00."), "{e}");
    assert!(
        l.err("Set-OrganizationConfig -ActivityBasedAuthenticationTimeoutInterval 08:00:01")
            .await
            .contains("out of range")
    );
    l.ok("Set-OrganizationConfig -ActivityBasedAuthenticationTimeoutInterval 08:00:00 -ActivityBasedAuthenticationTimeoutEnabled $true").await;
    assert_eq!(l.store.activity_timeout().await.unwrap(), (false, 28800));
    // The default policy is looked up before the ADFS settings are validated, and nothing is saved on an error.
    let e = l
        .err("Set-OrganizationConfig -DefaultAuthenticationPolicy nope -AdfsIssuer $null")
        .await;
    assert!(e.contains("couldn't be found"), "{e}");
    assert_eq!(
        l.store.adfs_config().await.unwrap().issuer.as_deref(),
        Some("https://adfs.contoso.com/adfs/ls/")
    );
}

#[tokio::test]
async fn mailbox_auto_reply_configuration_shares_the_ews_oof_settings() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    let id = l.id("ann@contoso.com").await;
    // Defaults: UserOofSettings.CreateDefault (Disabled), no duration (DateTime.MinValue).
    let o = sq(&l.ok("Get-MailboxAutoReplyConfiguration Ann --fl AutoReplyState,StartTime,EndTime,InternalMessage").await);
    assert!(
        o.contains("AutoReplyState : Disabled") && o.contains("StartTime : 1/1/0001 12:00:00 AM"),
        "{o}"
    );
    // ValidateWrite.
    assert!(
        l.err("Set-MailboxAutoReplyConfiguration Ann -AutoReplyState Scheduled")
            .await
            .contains("end time that you entered occurs before the start time")
    );
    let e = l.err("Set-MailboxAutoReplyConfiguration Ann -AutoReplyState Scheduled -StartTime '2020-01-01 08:00:00' -EndTime '2020-01-02 08:00:00'").await;
    assert!(e.contains("occurs before the current time"), "{e}");
    assert!(
        l.err("Set-MailboxAutoReplyConfiguration Ann -CreateOOFEvent $true")
            .await
            .contains("you need to schedule an automatic reply message")
    );
    assert!(
        l.err("Set-MailboxAutoReplyConfiguration Ann -AutoReplyState Bogus")
            .await
            .contains("Disabled, Enabled, Scheduled")
    );
    assert!(
        l.err("Set-MailboxAutoReplyConfiguration Ann -StartTime nonsense")
            .await
            .contains("System.DateTime")
    );
    l.ok("Set-MailboxAutoReplyConfiguration Ann -AutoReplyState Enabled -InternalMessage 'Away' -ExternalMessage 'Out' -ExternalAudience Known -OOFEventSubject Trip").await;
    // The EWS side sees it.
    let oof = ex_pim::Oof::load(&l.store, id).await.unwrap();
    assert_eq!(
        (
            oof.state,
            oof.internal_reply.as_str(),
            oof.external_audience
        ),
        (ex_pim::OofState::Enabled, "Away", ex_pim::Audience::Known)
    );
    let o = sq(&l.ok("Get-MailboxAutoReplyConfiguration Ann --fl").await);
    assert!(
        o.contains("ExternalMessage : Out")
            && o.contains("OOFEventSubject : Trip")
            && o.contains("ExternalAudience : Known"),
        "{o}"
    );
    // A change made through EWS/OWA shows too, and a later shell change keeps the other fields.
    let mut oof = ex_pim::Oof::load(&l.store, id).await.unwrap();
    oof.internal_reply = "Back Monday".into();
    oof.save(&l.store, id).await.unwrap();
    l.ok("Set-MailboxAutoReplyConfiguration Ann -AutoReplyState Disabled")
        .await;
    let o = sq(&l.ok("Get-MailboxAutoReplyConfiguration Ann --fl").await);
    assert!(
        o.contains("InternalMessage : Back Monday") && o.contains("AutoReplyState : Disabled"),
        "{o}"
    );
}

#[tokio::test]
async fn pop_and_imap_settings_and_the_cas_mailbox_switches() {
    use ex_directory::popimap::{LoginType, Protocol, ServerSettings, UserSettings};
    let l = lab().await;
    // A vanilla server (analysis/live/config-server.txt).
    let o = sq(&l.ok("Get-PopSettings --fl Banner,LoginType,MaxConnectionsPerUser,MessageRetrievalSortOrder,AuthenticatedConnectionTimeout,PreAuthenticatedConnectionTimeout,MaxConnections").await);
    assert_eq!(
        o,
        "Banner : The Microsoft Exchange POP3 service is ready. LoginType : SecureLogin MaxConnectionsPerUser : 16 MessageRetrievalSortOrder : Ascending AuthenticatedConnectionTimeout : 00:30:00 PreAuthenticatedConnectionTimeout : 00:01:00 MaxConnections : 2147483647"
    );
    // Validation of the ranges, the enumerations and the server.
    let e = l
        .err("Set-PopSettings -PreAuthenticatedConnectionTimeout 00:00:10")
        .await;
    assert!(e.contains("The property, (00:00:10), is out of range. The valid range is from 00:00:30 to 01:00:00."), "{e}");
    let e = l.err("Set-ImapSettings -MaxConnectionsPerUser 0").await;
    assert!(
        e.contains("The property, (0), is out of range. The valid range is from 1 to 2147483647."),
        "{e}"
    );
    assert!(
        l.err("Set-PopSettings -LoginType Nope")
            .await
            .contains("PlainTextLogin, PlainTextAuthentication, SecureLogin")
    );
    assert!(
        l.err("Get-PopSettings -Server nosuch")
            .await
            .contains("Exchange server \"nosuch\" wasn't found.")
    );
    // A change prints the restart warning and is seen by the service (it reads the store).
    let w = l.warn("Set-PopSettings -Banner Hello -LoginType PlainTextLogin -MaxConnectionsPerUser 3 -MessageRetrievalSortOrder Descending -AuthenticatedConnectionTimeout 00:10:00").await;
    assert!(w.contains("Changes to POP3 settings will only take effect after all Microsoft Exchange POP3 services are restarted on server DC1."), "{w}");
    let s = ServerSettings::load(&l.store, Protocol::Pop).await;
    assert_eq!(
        (
            s.banner.as_str(),
            s.login_type,
            s.max_connections_per_user,
            s.sort_ascending,
            s.authenticated_timeout
        ),
        ("Hello", LoginType::PlainTextLogin, 3, false, 600)
    );
    assert_eq!(
        ServerSettings::load(&l.store, Protocol::Imap).await,
        ServerSettings::defaults(Protocol::Imap),
        "IMAP has its own object"
    );
    let o = sq(&l.ok("Get-PopSettings --fl Banner,LoginType,MessageRetrievalSortOrder,AuthenticatedConnectionTimeout").await);
    assert_eq!(
        o,
        "Banner : Hello LoginType : PlainTextLogin MessageRetrievalSortOrder : Descending AuthenticatedConnectionTimeout : 00:10:00"
    );
    assert_eq!(
        l.warn("Set-PopSettings -Banner Hello").await,
        "",
        "no change, no warning"
    );
    l.ok("Set-ImapSettings -Banner 'Hi there' -MaxConnectionFromSingleIP 5 -MessageRetrievalMimeFormat HtmlOnly").await;
    let s = ServerSettings::load(&l.store, Protocol::Imap).await;
    assert_eq!(
        (
            s.banner.as_str(),
            s.max_connection_from_single_ip,
            s.mime_format
        ),
        ("Hi there", 5, 1)
    );

    // The per-mailbox switches.
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw")
        .await;
    let o = sq(&l.ok("Get-CASMailbox Ann --fl PopEnabled,ImapEnabled,PopUseProtocolDefaults,PopMessagesRetrievalMimeFormat,ImapEnableExactRFC822Size").await);
    assert_eq!(
        o,
        "PopEnabled : True ImapEnabled : True PopUseProtocolDefaults : True PopMessagesRetrievalMimeFormat : BestBodyFormat ImapEnableExactRFC822Size : False"
    );
    l.ok("Set-CASMailbox Ann -PopEnabled $false -ImapUseProtocolDefaults $false -ImapMessagesRetrievalMimeFormat TextOnly -PopForceICalForCalendarRetrievalOption $true").await;
    let id = l.id("ann@contoso.com").await;
    assert!(
        !ex_directory::popimap::protocol_enabled(&l.store, id, Protocol::Pop)
            .await
            .unwrap()
    );
    assert!(
        ex_directory::popimap::protocol_enabled(&l.store, id, Protocol::Imap)
            .await
            .unwrap()
    );
    let u = UserSettings::load(&l.store, id, Protocol::Imap)
        .await
        .unwrap();
    assert!(!u.use_protocol_defaults && u.messages_retrieval_mime_format == 0);
    let o = sq(&l.ok("Get-CASMailbox Ann --fl PopEnabled,ImapUseProtocolDefaults,ImapMessagesRetrievalMimeFormat,PopForceICalForCalendarRetrievalOption").await);
    assert_eq!(
        o,
        "PopEnabled : False ImapUseProtocolDefaults : False ImapMessagesRetrievalMimeFormat : TextOnly PopForceICalForCalendarRetrievalOption : True"
    );
    // Another mailbox is untouched; the default view lists the protocols.
    let t = l.ok("Get-CASMailbox").await;
    assert!(
        t.contains("Ann") && t.contains("Bob") && t.contains("PopEnabled"),
        "{t}"
    );
    assert!(sq(&l.ok("Get-CASMailbox Bob --fl PopEnabled").await).contains("PopEnabled : True"));
    assert!(
        l.err("Set-CASMailbox Ann -ImapMessagesRetrievalMimeFormat Bogus")
            .await
            .contains("TextOnly, HtmlOnly")
    );
    assert!(
        l.err("Get-CASMailbox Nobody")
            .await
            .contains("couldn't be found")
    );
}

#[tokio::test]
async fn receive_connectors_start_as_the_five_default_connectors_of_a_fresh_server() {
    let l = lab().await;
    let out = l.ok("Get-ReceiveConnector").await;
    for id in [
        "DC1\\Default DC1",
        "DC1\\Client Proxy DC1",
        "DC1\\Default Frontend DC1",
        "DC1\\Outbound Proxy Frontend DC1",
        "DC1\\Client Frontend DC1",
    ] {
        assert!(out.contains(id), "{id} in {out}");
    }
    assert!(
        out.contains("{0.0.0.0:2525, [::]:2525}") && out.contains("{[::]:587, 0.0.0.0:587}"),
        "{out}"
    );
    let o = sq(&l
        .ok("Get-ReceiveConnector 'DC1\\Default Frontend DC1' --fl")
        .await);
    for want in [
        "TransportRole : FrontendTransport",
        "AuthMechanism : Tls, Integrated, BasicAuth, BasicAuthRequireTLS, ExchangeServer",
        "PermissionGroups : AnonymousUsers, ExchangeServers, ExchangeLegacyServers",
        "MaxMessageSize : 36 MB (37,748,736 bytes)",
        "MaxRecipientsPerMessage : 200",
        "MaxHeaderSize : 256 KB (262,144 bytes)",
        "ConnectionTimeout : 00:10:00",
        "ConnectionInactivityTimeout : 00:05:00",
        "MaxLogonFailures : 3",
        "TarpitInterval : 00:00:05",
        "Fqdn : dc1.contoso.com",
        "ProtocolLoggingLevel : Verbose",
        "SmtpUtf8Enabled : True",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    let o = sq(&l.ok("Get-ReceiveConnector 'Default DC1' --fl").await);
    assert!(
        o.contains("MaxRecipientsPerMessage : 5000")
            && o.contains(
                "PermissionGroups : ExchangeUsers, ExchangeServers, ExchangeLegacyServers"
            ),
        "{o}"
    );
    let o = sq(&l
        .ok("Get-ReceiveConnector 'Client Frontend DC1' --fl")
        .await);
    assert!(
        o.contains("AuthMechanism : Tls, Integrated, BasicAuth, BasicAuthRequireTLS ")
            && o.contains("EnableAuthGSSAPI : True")
            && o.contains("MessageRateLimit : 5"),
        "{o}"
    );
    let o = sq(&l
        .ok("Get-ReceiveConnector 'Outbound Proxy Frontend DC1' --fl")
        .await);
    assert!(
        o.contains("TarpitInterval : 00:00:00") && o.contains("PermissionGroups : ExchangeServers"),
        "{o}"
    );
    assert_eq!(
        l.err("Get-ReceiveConnector Nope").await,
        "The operation couldn't be performed because object 'Nope' couldn't be found on 'dc1.contoso.com'."
    );
}

#[tokio::test]
async fn receive_connectors_follow_the_receive_connector_tasks() {
    let l = lab().await;
    // Usage Internal: ExchangeServers permission group, Tls + ExchangeServer, size without value, 100 percent per source.
    l.ok("New-ReceiveConnector -Name Relay -Internal -Bindings 10.0.0.5:2526 -RemoteIPRanges 10.0.0.0/24,192.168.1.1-192.168.1.9").await;
    let o = sq(&l.ok("Get-ReceiveConnector Relay --fl").await);
    for want in [
        "Identity : DC1\\Relay",
        "Bindings : {10.0.0.5:2526}",
        "RemoteIPRanges : {10.0.0.0/24, 192.168.1.1-192.168.1.9}",
        "PermissionGroups : ExchangeServers, ExchangeLegacyServers",
        "AuthMechanism : Tls, ExchangeServer",
        "SizeEnabled : EnabledWithoutValue",
        "MaxInboundConnectionPercentagePerSource : 100",
        "MaxInboundConnection : 5000",
        "MaxInboundConnectionPerSource : 20",
        "MaxProtocolErrors : 5",
        "TransportRole : HubTransport",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    // Client usage binds to 587.
    l.ok("New-ReceiveConnector -Name Clients -Client -TransportRole FrontendTransport -RemoteIPRanges 10.9.0.0/16").await;
    let o = sq(&l.ok("Get-ReceiveConnector Clients --fl").await);
    assert!(
        o.contains("Bindings : {0.0.0.0:587}")
            && o.contains("PermissionGroups : ExchangeUsers")
            && o.contains("AuthMechanism : Tls, Integrated, BasicAuth, BasicAuthRequireTLS"),
        "{o}"
    );
    // Set: parameters, ranges and the multi-valued Add/Remove syntax.
    l.ok("Set-ReceiveConnector Relay -MaxMessageSize 20MB -MaxRecipientsPerMessage 50 -Banner '220 hello there' -TarpitInterval 00:00:02 -RemoteIPRanges @{Add='10.1.0.1'; Remove='10.0.0.0/24'}").await;
    let o = sq(&l.ok("Get-ReceiveConnector Relay --fl").await);
    for want in [
        "MaxMessageSize : 20 MB (20,971,520 bytes)",
        "MaxRecipientsPerMessage : 50",
        "Banner : 220 hello there",
        "RemoteIPRanges : {192.168.1.1-192.168.1.9, 10.1.0.1}",
        "TarpitInterval : 00:00:02",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    assert!(l.warn("Set-ReceiveConnector Relay -TarpitInterval 00:00:20").await.contains("Setting the TarpitInterval or AuthTarpitInterval property to a value more than a few seconds"));
    // Errors.
    let e = l
        .err("New-ReceiveConnector -Name Relay -Internet -Bindings 10.0.0.9:2530")
        .await;
    assert!(e.starts_with("Active Directory operation failed on dc1.contoso.com. The object 'CN=Relay,CN=SMTP Receive Connectors,CN=Protocols,CN=DC1,"), "{e}");
    assert_eq!(
        l.err("New-ReceiveConnector -Name 'A\\B' -Internal -RemoteIPRanges 10.0.0.1")
            .await,
        "\"A\\B\" isn't a valid value for the \"Name\" parameter. The value must not contain any of the following: { '\\' }."
    );
    assert_eq!(
        l.err("New-ReceiveConnector -Name X -Internet").await,
        "Cannot process command because of one or more missing mandatory parameters: Bindings."
    );
    assert_eq!(
        l.err("New-ReceiveConnector -Name X -Usage Internet").await,
        "You must specify a value for the Bindings parameter for connectors that are configured for Internet usage."
    );
    assert_eq!(
        l.err("New-ReceiveConnector -Name X -Usage Internal").await,
        "If you use the Internal switch, or if you set the value of the Usage parameter to Internal, you must also specify a value for the RemoteIPRanges parameter."
    );
    assert_eq!(
        l.err("New-ReceiveConnector -Name X -Usage Custom").await,
        "Provide values for the Bindings and RemoteIPRanges parameters."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -PermissionGroups Custom")
            .await,
        "You can't use Custom to specify PermissionGroups."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -AuthMechanism BasicAuthRequireTLS")
            .await,
        "If BasicAuthRequireTLS is set, TLS must also be set as an authentication mechanism."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -RequireTLS $true -AuthMechanism None")
            .await,
        "If RequireTLS is set, TLS must also be set as an authentication mechanism."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -ConnectionTimeout 00:01:00 -ConnectionInactivityTimeout 00:02:00").await,
        "ConnectionTimeout must be greater than or equal to ConnectionInactivityTimeout."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -Banner 'hello'").await,
        "The banner must start with a status code of 220 and contain only seven bit ASCII characters."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -ChunkingEnabled $false")
            .await,
        "You can't set the ChunkingEnabled parameter to $false if the BinaryMimeEnabled parameter is set to $true."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -AdvertiseClientSettings $true")
            .await,
        "The AdvertiseClientSettings parameter can't be set to $true on a Receive connector unless ExchangeUsers is added to the list specified in the PermissionGroups parameter."
    );
    assert_eq!(
        l.err("Set-ReceiveConnector Relay -Bindings 224.0.0.1:25")
            .await,
        "Binding addresses cannot be a multicast or a broadcast address."
    );
    assert!(
        l.err("Set-ReceiveConnector Relay -MaxHopCount 501")
            .await
            .contains("The property, (501), is out of range. The valid range is from 1 to 500.")
    );
    assert!(
        l.err("Set-ReceiveConnector Relay -MaxMessageSize 1KB")
            .await
            .contains("The valid range is from 64 KB (65,536 bytes) to 2 GB (2,147,483,647 bytes)")
    );
    // The same binding and an overlapping remote range conflicts; another role never shares a binding.
    assert!(l.err("New-ReceiveConnector -Name Dup -Internal -Bindings 10.0.0.5:2526 -RemoteIPRanges 192.168.1.5-192.168.1.20").await.contains("A Receive connector must have a unique combination"));
    assert!(l.err("New-ReceiveConnector -Name Dup -Internal -Bindings 10.0.0.5:2526 -RemoteIPRanges 8.8.8.8 -TransportRole FrontendTransport").await.contains("must listen on unique local IP address & port bindings"));
    // Remove, including the defaults; the removal sticks.
    l.ok("Remove-ReceiveConnector Relay -Confirm:$false").await;
    l.ok("Remove-ReceiveConnector 'DC1\\Client Proxy DC1'")
        .await;
    let out = l.ok("Get-ReceiveConnector").await;
    assert!(
        !out.contains("Relay")
            && !out.contains("Client Proxy")
            && out.contains("Default Frontend DC1"),
        "{out}"
    );
    assert!(
        l.err("Remove-ReceiveConnector Relay")
            .await
            .contains("couldn't be found")
    );
}

#[tokio::test]
async fn transport_config_follows_the_transport_config_tasks() {
    let l = lab().await;
    let o = sq(&l.ok("Get-TransportConfig --fl").await);
    for want in [
        "MaxSendSize : 10 MB (10,485,760 bytes)",
        "MaxReceiveSize : 10 MB (10,485,760 bytes)",
        "MaxRecipientEnvelopeLimit : 500",
        "Rfc2231EncodingEnabled : False",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    // The default view is the ListControl of exchange.format.ps1xml: its properties in its order (the ones exmail has).
    let o = l.ok("Get-TransportConfig").await;
    let names: Vec<&str> = o
        .lines()
        .filter_map(|x| x.split_once(" : ").map(|(n, _)| n.trim()))
        .collect();
    assert_eq!(
        names,
        [
            "ExternalPostmasterAddress",
            "InternalSMTPServers",
            "JournalingReportNdrTo",
            "MaxDumpsterTime",
            "MaxReceiveSize",
            "MaxRecipientEnvelopeLimit",
            "MaxSendSize",
            "OpenDomainRoutingEnabled",
            "Rfc2231EncodingEnabled"
        ],
        "{o}"
    );
    l.ok("Set-TransportConfig -MaxReceiveSize 25MB -MaxSendSize unlimited -MaxRecipientEnvelopeLimit 1000 -InternalSMTPServers 10.0.0.1,10.0.1.0/24 -Rfc2231EncodingEnabled $true").await;
    let o = sq(&l.ok("Get-TransportConfig --fl").await);
    for want in [
        "MaxSendSize : Unlimited",
        "MaxReceiveSize : 25 MB (26,214,400 bytes)",
        "MaxRecipientEnvelopeLimit : 1000",
        "InternalSMTPServers : {10.0.0.1, 10.0.1.0/24}",
        "Rfc2231EncodingEnabled : True",
    ] {
        assert!(o.contains(want), "{want} in {o}");
    }
    l.ok("Set-TransportConfig -InternalSMTPServers @{Remove='10.0.0.1'} -MaxRecipientEnvelopeLimit Unlimited").await;
    let o = sq(&l.ok("Get-TransportConfig --fl").await);
    assert!(
        o.contains("InternalSMTPServers : {10.0.1.0/24}")
            && o.contains("MaxRecipientEnvelopeLimit : Unlimited"),
        "{o}"
    );
    assert!(
        l.err("Set-TransportConfig -MaxReceiveSize 3GB")
            .await
            .contains("is out of range")
    );
    assert_eq!(
        l.err("Set-TransportConfig -ExternalPostmasterAddress nonsense")
            .await,
        "The postmaster address is invalid."
    );
    assert!(
        l.err("Set-TransportConfig -InternalSMTPServers notanip")
            .await
            .contains("Microsoft.Exchange.Data.IPRange")
    );
    assert!(
        l.err("Get-TransportConfig Other")
            .await
            .contains("couldn't be found")
    );
}

#[tokio::test]
async fn junk_email_configuration_validation_and_merged_safe_lists() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw")
        .await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw")
        .await;
    // A malformed entry, the owner address and an address of the organization fail; nothing is saved.
    let e = l
        .err("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains 'not an address@@'")
        .await;
    assert!(
        e.contains("Property = BlockedSendersAndDomains")
            && e.contains(
                "\"not an address@@\" is an invalid address and can't be added to Blocked Senders"
            ),
        "{e}"
    );
    let e = l
        .err("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains ann@contoso.com")
        .await;
    assert!(e.contains("\"ann@contoso.com\" is your email address or domain and can't be added to your Blocked Senders list"), "{e}");
    let e = l
        .err("Set-MailboxJunkEmailConfiguration Ann -TrustedSendersAndDomains bob@contoso.com")
        .await;
    assert!(e.contains("\"bob@contoso.com\" is in your organization and can't be added to Safe Senders and Recipients"), "{e}");
    // The owner's domain is refused, duplicates collapse.
    assert!(
        l.err("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains contoso.com")
            .await
            .contains("\"@contoso.com\" is your email address or domain")
    );
    l.ok("Set-MailboxJunkEmailConfiguration Ann -BlockedSendersAndDomains @{Add='@y.org','Y.ORG'}")
        .await;
    assert!(
        l.ok("Get-MailboxJunkEmailConfiguration Ann --fl BlockedSendersAndDomains")
            .await
            .contains("{y.org}")
    );
    l.ok("Set-MailboxJunkEmailConfiguration Ann -TrustedSendersAndDomains friend@z.org,partner.example -TrustedRecipientsAndDomains ignored.example").await;
    let g = l.ok("Get-MailboxJunkEmailConfiguration Ann --fl TrustedSendersAndDomains,TrustedRecipientsAndDomains").await;
    assert_eq!(
        g.matches("{friend@z.org, partner.example}").count(),
        2,
        "{g}"
    );
}

// ---------------------------------------------------------------------------------------------- mobile devices

mod mobile {
    use super::*;
    use chrono::{TimeZone, Utc};
    use ex_directory::shell::{
        BoxFut, LogMailed, MobileDeviceInfo, MobileDevices, WipeCancel, WipeStart,
    };
    use std::sync::{Arc, Mutex};

    /// A device store in memory, with the rules the ActiveSync crate's store has (conflict, too late to cancel).
    #[derive(Default)]
    struct Fake(Mutex<Vec<(i64, MobileDeviceInfo)>>);

    impl MobileDevices for Fake {
        fn list(
            &self,
            account_id: Option<i64>,
        ) -> BoxFut<'_, Result<Vec<(i64, MobileDeviceInfo)>, String>> {
            Box::pin(async move {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(a, _)| account_id.is_none_or(|x| x == *a))
                    .cloned()
                    .collect())
            })
        }
        fn start_wipe(
            &self,
            account_id: i64,
            device_id: String,
            account_only: bool,
            requestor: Option<String>,
            addresses: Vec<String>,
        ) -> BoxFut<'_, Result<WipeStart, String>> {
            Box::pin(async move {
                let mut all = self.0.lock().unwrap();
                let Some((_, d)) = all
                    .iter_mut()
                    .find(|(a, d)| *a == account_id && d.device_id == device_id)
                else {
                    return Ok(WipeStart::NoDevice);
                };
                let pending = |req: Option<chrono::DateTime<Utc>>,
                               ack: Option<chrono::DateTime<Utc>>| {
                    req.is_some_and(|r| ack.is_none_or(|a| r > a))
                };
                if account_only && pending(d.wipe_request, d.wipe_ack)
                    || !account_only
                        && pending(d.account_only_wipe_request, d.account_only_wipe_ack)
                {
                    return Ok(WipeStart::Conflict);
                }
                let now = Utc::now();
                if account_only {
                    (
                        d.account_only_wipe_request,
                        d.account_only_wipe_sent,
                        d.account_only_wipe_ack,
                        d.account_only_wipe_requestor,
                    ) = (Some(now), None, None, requestor);
                } else {
                    (d.wipe_request, d.wipe_sent, d.wipe_ack, d.wipe_requestor) =
                        (Some(now), None, None, requestor);
                }
                let _ = addresses;
                Ok(WipeStart::Started)
            })
        }
        fn cancel_wipe(
            &self,
            account_id: i64,
            device_id: String,
        ) -> BoxFut<'_, Result<WipeCancel, String>> {
            Box::pin(async move {
                let mut all = self.0.lock().unwrap();
                let Some((_, d)) = all
                    .iter_mut()
                    .find(|(a, d)| *a == account_id && d.device_id == device_id)
                else {
                    return Ok(WipeCancel::NoDevice);
                };
                if d.wipe_sent.is_some()
                    || d.wipe_ack.is_some()
                    || d.account_only_wipe_sent.is_some()
                    || d.account_only_wipe_ack.is_some()
                {
                    return Ok(WipeCancel::TooLate);
                }
                (d.wipe_request, d.account_only_wipe_request) = (None, None);
                Ok(WipeCancel::Canceled)
            })
        }
        fn remove(&self, account_id: i64, device_id: String) -> BoxFut<'_, Result<bool, String>> {
            Box::pin(async move {
                let mut all = self.0.lock().unwrap();
                let n = all.len();
                all.retain(|(a, d)| !(*a == account_id && d.device_id == device_id));
                Ok(all.len() < n)
            })
        }
        fn mailbox_log(&self, _: i64, _: String) -> BoxFut<'_, Result<Option<String>, String>> {
            Box::pin(async { Ok(None) })
        }
        fn send_mailbox_log(
            &self,
            _: i64,
            _: String,
            _: Vec<String>,
            _: Vec<String>,
        ) -> BoxFut<'_, Result<LogMailed, String>> {
            Box::pin(async { Ok(LogMailed::NoLogs) })
        }
    }

    fn guid_of(id: &str) -> String {
        format!(
            "00000000-0000-4000-8000-{:012x}",
            id.bytes().fold(0u64, |h, b| h * 131 + u64::from(b)) % (1 << 48)
        )
    }

    fn device(id: &str, ty: &str, version: &str) -> MobileDeviceInfo {
        MobileDeviceInfo {
            device_id: id.into(),
            device_type: ty.into(),
            guid: guid_of(id),
            user_agent: Some("Apple-iPhone/1.0".into()),
            model: Some("iPhone".into()),
            phone_number: Some("+49 170 1234567".into()),
            first_sync: Some(Utc.with_ymd_and_hms(2026, 12, 5, 15, 48, 1).unwrap()),
            last_sync_success: Some(Utc.with_ymd_and_hms(2026, 12, 6, 8, 0, 0).unwrap()),
            client_version: Some(version.into()),
            remote_wipe_supported: version.parse::<f64>().unwrap_or(0.0) >= 14.0,
            policy_application_status: "NotApplied".into(),
            policy_applied: Some("Default".into()),
            folders_synced: 3,
            ..Default::default()
        }
    }

    async fn world() -> (Lab, Arc<Fake>) {
        let mut l = lab().await;
        let fake = Arc::new(Fake::default());
        l.env.devices = Some(fake.clone());
        l.ok("New-Mailbox -Name 'Alice A' -Alias alice -UserPrincipalName alice@contoso.com -Password secret1").await;
        l.ok("New-Mailbox -Name 'Bob B' -Alias bob -UserPrincipalName bob@contoso.com -Password secret1").await;
        let (a, b) = (
            l.id("alice@contoso.com").await,
            l.id("bob@contoso.com").await,
        );
        *fake.0.lock().unwrap() = vec![
            (a, device("APPL1111", "iPhone", "14.1")),
            (a, device("OLDWM2222", "WP", "12.1")),
            (b, device("APPL3333", "iPhone", "16.1")),
        ];
        (l, fake)
    }

    #[tokio::test]
    async fn get_mobile_device_lists_by_mailbox_identity_and_filter() {
        let (l, _) = world().await;
        let all = l.ok("Get-MobileDevice").await;
        assert!(
            all.contains("APPL1111") && all.contains("OLDWM2222") && all.contains("APPL3333"),
            "{all}"
        );
        // The default table.
        assert!(
            sq(&all).starts_with(
                "Name DeviceType DeviceId DeviceUserAgent DeviceModel FirstSyncTime UserDisplayName"
            ),
            "{all}"
        );
        let alice = l.ok("Get-MobileDevice -Mailbox alice").await;
        assert!(
            alice.contains("APPL1111") && !alice.contains("APPL3333"),
            "{alice}"
        );
        // Every identity form: canonical name, mailbox\\ExchangeActiveSyncDevices\\Type§Id, GUID.
        for id in [
            "contoso.com/Users/Alice A/ExchangeActiveSyncDevices/iPhone\u{a7}APPL1111",
            "Alice A\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL1111",
            "iPhone\u{a7}APPL1111",
        ] {
            let one = l
                .ok(&format!("Get-MobileDevice -Identity '{id}' --fl"))
                .await;
            assert!(sq(&one).contains("Identity : contoso.com/Users/Alice A/ExchangeActiveSyncDevices/iPhone\u{a7}APPL1111"), "{id}: {one}");
            assert!(
                sq(&one).contains("DeviceId : APPL1111")
                    && sq(&one).contains("Name : iPhone\u{a7}APPL1111"),
                "{one}"
            );
        }
        let by_guid = l
            .ok(&format!(
                "Get-MobileDevice -Identity {} --fl DeviceId",
                guid_of("OLDWM2222")
            ))
            .await;
        assert!(
            by_guid.contains("OLDWM2222") && !by_guid.contains("APPL1111"),
            "{by_guid}"
        );
        let f = l
            .ok("Get-MobileDevice -Filter \"DeviceType -eq 'WP'\"")
            .await;
        assert!(f.contains("OLDWM2222") && !f.contains("APPL1111"), "{f}");
        let sorted = l.ok("Get-MobileDevice -SortBy DeviceId:Descending").await;
        assert!(
            sorted.find("OLDWM2222").unwrap() < sorted.find("APPL1111").unwrap(),
            "{sorted}"
        );
        // ResultSize warns like the other getters.
        let w = l.warn("Get-MobileDevice -ResultSize 1").await;
        assert!(
            w.contains("There are more results available than are currently displayed"),
            "{w}"
        );
        // Client switches: only ActiveSync devices exist.
        assert!(
            l.ok("Get-MobileDevice -ActiveSync")
                .await
                .contains("APPL1111")
        );
        assert!(
            !l.ok("Get-MobileDevice -OWAforDevices")
                .await
                .contains("APPL1111")
        );
    }

    #[tokio::test]
    async fn get_mobile_device_errors_follow_exchange() {
        let (l, _) = world().await;
        assert_eq!(
            l.err("Get-MobileDevice -Identity nonexist").await,
            "The mobile device nonexist cannot be found."
        );
        assert_eq!(
            l.err("Get-MobileDevice -Mailbox nobodyx").await,
            "Couldn't find 'nobodyx' as a recipient."
        );
        assert!(
            l.err("Get-MobileDevice -Mailbox alice -Identity x")
                .await
                .contains("Parameter set cannot be resolved using the specified named parameters.")
        );
        assert!(
            l.err("Get-MobileDevice -Filter \"Nope -eq 1\"")
                .await
                .contains("is not a recognized filterable property")
        );
    }

    #[tokio::test]
    async fn statistics_show_the_wipe_state() {
        let (l, fake) = world().await;
        let out = sq(&l.ok("Get-MobileDeviceStatistics -Mailbox alice").await);
        assert!(
            out.contains("DeviceID : APPL1111") && out.contains("DeviceID : OLDWM2222"),
            "{out}"
        );
        assert!(
            out.contains("Status : DeviceOk") && out.contains("RecoveryPassword : ********"),
            "{out}"
        );
        // The phone number is masked but for its last four characters.
        assert!(out.contains("DevicePhoneNumber : ***********4567"), "{out}");
        assert!(
            out.contains("IsRemoteWipeSupported : True")
                && out.contains("IsRemoteWipeSupported : False"),
            "{out}"
        );
        assert!(
            out.contains("NumberOfFoldersSynced : 3")
                && out.contains("DevicePolicyApplied : Default")
                && out.contains("ClientType : EAS"),
            "{out}"
        );
        assert!(
            out.contains("LastSuccessSync : 12/6/2026 8:00:00 AM")
                && out.contains("FirstSyncTime : 12/5/2026 3:48:01 PM"),
            "{out}"
        );
        let id = "Get-MobileDeviceStatistics -Identity 'Alice A\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL1111'";
        assert!(sq(&l.ok(id).await).contains(
            "Identity : contoso.com/Users/Alice A/ExchangeActiveSyncDevices/iPhone\u{a7}APPL1111"
        ));
        // Pending: a device that speaks 14.x can be wiped, one that does not is blocked.
        l.ok("Clear-MobileDevice 'Alice A\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL1111' -Confirm:$false").await;
        l.ok("Clear-MobileDevice 'Alice A\\ExchangeActiveSyncDevices\\WP\u{a7}OLDWM2222' -Confirm:$false").await;
        let out = sq(&l.ok("Get-MobileDeviceStatistics -Mailbox alice").await);
        assert!(
            out.contains("Status : DeviceWipePending") && out.contains("Status : DeviceBlocked"),
            "{out}"
        );
        assert!(out.contains("StatusNote : You'll receive an email message that lets you know when the remote device wipe is complete."), "{out}");
        // Acknowledged.
        fake.0.lock().unwrap()[0].1.wipe_ack = Some(Utc::now());
        let out = sq(&l.ok("Get-MobileDeviceStatistics -Mailbox alice").await);
        assert!(
            out.contains("Status : DeviceWipeSucceeded")
                && out.contains("For security reasons, your device will continue wiping data"),
            "{out}"
        );
        assert!(
            l.err("Get-MobileDeviceStatistics -Mailbox nobodyx")
                .await
                .contains("Couldn't find 'nobodyx' as a recipient.")
        );
        assert_eq!(
            l.err("Get-MobileDeviceStatistics -Identity nonexist").await,
            "The mobile device nonexist cannot be found."
        );
        // -GetMailboxLog: there are no mailbox logs.
        assert!(
            l.err("Get-MobileDeviceStatistics -Mailbox alice -GetMailboxLog")
                .await
                .starts_with("Logs couldn't be retrieved for your mobile device.")
        );
    }

    #[tokio::test]
    async fn clear_mobile_device_starts_cancels_and_validates() {
        let (l, fake) = world().await;
        let alice = "Alice A\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL1111";
        l.ok(&format!("Clear-MobileDevice '{alice}' -NotificationEmailAddresses bob@contoso.com -Confirm:$false")).await;
        assert!(fake.0.lock().unwrap()[0].1.wipe_request.is_some());
        // The other kind of wipe is refused while one is pending (the lab text of ConflictOperationException).
        assert_eq!(
            l.err(&format!(
                "Clear-MobileDevice '{alice}' -AccountOnly -Confirm:$false"
            ))
            .await,
            "EAS Version 16.1 or greator is required and the EAS version of client is 14.1"
        );
        let bob = "Bob B\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL3333";
        l.ok(&format!(
            "Clear-MobileDevice '{bob}' -AccountOnly -Confirm:$false"
        ))
        .await;
        assert_eq!(
            l.err(&format!("Clear-MobileDevice '{bob}' -Confirm:$false"))
                .await,
            "Regular Remote Wipe is not allowed when AccountOnly remote Wipe is pending."
        );
        // -Cancel before the device saw the wipe.
        assert_eq!(
            l.warn(&format!(
                "Clear-MobileDevice '{alice}' -Cancel -Confirm:$false"
            ))
            .await,
            ""
        );
        assert!(fake.0.lock().unwrap()[0].1.wipe_request.is_none());
        // Once the wipe was sent, it can't be cancelled.
        l.ok(&format!("Clear-MobileDevice '{alice}' -Confirm:$false"))
            .await;
        fake.0.lock().unwrap()[0].1.wipe_sent = Some(Utc::now());
        let w = l
            .warn(&format!(
                "Clear-MobileDevice '{alice}' -Cancel -Confirm:$false"
            ))
            .await;
        assert!(
            w.contains(&format!(
                "WARNING: The wipe can't be canceled on the device: {alice}"
            )),
            "{w}"
        );
        assert!(fake.0.lock().unwrap()[0].1.wipe_request.is_some());
        // Addresses that are no recipients are a warning, not an error.
        let w = l.warn(&format!("Clear-MobileDevice '{bob}' -Cancel -NotificationEmailAddresses nobody@elsewhere.test -Confirm:$false")).await;
        assert!(
            w.contains("'nobody@elsewhere.test' isn't a valid SMTP address or alias."),
            "{w}"
        );
        assert_eq!(
            l.err("Clear-MobileDevice nonexist -Confirm:$false").await,
            "The mobile device nonexist cannot be found."
        );
        assert!(l.err("Clear-MobileDevice").await.contains("Identity"));
    }

    #[tokio::test]
    async fn remove_mobile_device_forgets_the_partnership() {
        let (l, fake) = world().await;
        l.ok("Remove-MobileDevice 'Alice A\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL1111' -Confirm:$false").await;
        let left: Vec<String> = fake
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, d)| d.device_id.clone())
            .collect();
        assert_eq!(left, ["OLDWM2222", "APPL3333"]);
        // The canonical form of a device that is gone: reported as an object that was not found.
        assert_eq!(
            l.err("Remove-MobileDevice 'contoso.com/Users/Alice A/ExchangeActiveSyncDevices/iPhone\u{a7}APPL1111' -Confirm:$false").await,
            "contoso.com/Users/Alice A/ExchangeActiveSyncDevices/iPhone\u{a7}APPL1111 wasn't found. Please make sure you've typed it correctly."
        );
        assert_eq!(
            l.err("Remove-MobileDevice nonexist -Confirm:$false").await,
            "The mobile device nonexist cannot be found."
        );
        // -WhatIf changes nothing.
        let w = l.ok("Remove-MobileDevice 'Bob B\\ExchangeActiveSyncDevices\\iPhone\u{a7}APPL3333' -WhatIf").await;
        assert!(w.starts_with("What if:"), "{w}");
        assert_eq!(fake.0.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_device_cmdlets_need_a_device_store() {
        let l = lab().await;
        l.ok("New-Mailbox -Name 'Alice A' -Alias alice -UserPrincipalName alice@contoso.com -Password secret1").await;
        assert_eq!(
            l.err("Get-MobileDevice").await,
            "The ActiveSync device store is not available in this process."
        );
    }

    /// `Get-ActiveSyncDevice` and its family: the `MobileDevice` cmdlets with the deprecation warning; the version is
    /// `DeviceActiveSyncVersion` and there is no `ClientVersion` (lab `Get-ActiveSyncDevice | fl *`).
    #[tokio::test]
    async fn the_activesync_device_cmdlets_warn_and_name_the_version() {
        let (l, fake) = world().await;
        let (all, warnings) = l.try_run("Get-ActiveSyncDevice -Mailbox alice --fl").await.unwrap();
        assert!(sq(&all).starts_with("DeviceActiveSyncVersion : "), "{all}");
        assert!(all.contains("APPL1111") && !all.contains("APPL3333") && !all.contains("ClientVersion"), "{all}");
        assert_eq!(warnings.matches("The Get-ActiveSyncDevice cmdlet will be removed").count(), 2, "{warnings}");
        assert!(warnings.contains("Use the Get-MobileDevice cmdlet instead."), "{warnings}");
        let (stats, warnings) = l.try_run("Get-ActiveSyncDeviceStatistics -Mailbox alice --fl").await.unwrap();
        assert!(sq(&stats).starts_with("DeviceActiveSyncVersion : "), "{stats}");
        assert!(!stats.contains("ClientVersion"), "{stats}");
        assert_eq!(warnings.matches("The Get-ActiveSyncDeviceStatistics cmdlet will be removed").count(), 1, "{warnings}");
        // the parameters Exchange hides on the old names
        assert!(l.err("Get-ActiveSyncDevice -ActiveSync").await.contains("parameter cannot be found"));
        assert!(l.err("Clear-ActiveSyncDevice -Identity iPhone\u{a7}APPL1111 -AccountOnly").await.contains("parameter cannot be found"));
        let w = l.warn("Clear-ActiveSyncDevice -Identity iPhone\u{a7}APPL1111").await;
        assert!(w.contains("Use the Clear-MobileDevice cmdlet instead."), "{w}");
        assert!(fake.0.lock().unwrap().iter().any(|(_, d)| d.device_id == "APPL1111" && d.wipe_request.is_some()));
        let w = l.warn("Remove-ActiveSyncDevice -Identity iPhone\u{a7}APPL3333").await;
        assert!(w.contains("Use the Remove-MobileDevice cmdlet instead."), "{w}");
        assert!(!fake.0.lock().unwrap().iter().any(|(_, d)| d.device_id == "APPL3333"));
    }

    /// The `ActiveSyncMailboxPolicy` cmdlets work on the same policies under their old parameter and property names.
    #[tokio::test]
    async fn the_activesync_policy_cmdlets_use_the_old_names() {
        let (l, _) = world().await;
        let (out, w) = l.try_run("New-ActiveSyncMailboxPolicy -Name ZZlegacy -DevicePasswordEnabled $true -MinDevicePasswordLength 6 --fl").await.unwrap();
        assert!(sq(&out).starts_with("AlphanumericDevicePasswordRequired : False DevicePasswordEnabled : True"), "{out}");
        assert!(sq(&out).contains("MinDevicePasswordLength : 6 IsDefaultPolicy : False"), "{out}");
        assert!(w.contains("Use the New-MobileDeviceMailboxPolicy cmdlet instead."), "{w}");
        assert!(sq(&l.ok("Get-MobileDeviceMailboxPolicy ZZlegacy --fl").await).contains("MinPasswordLength : 6"));
        l.ok("Set-ActiveSyncMailboxPolicy ZZlegacy -MaxDevicePasswordFailedAttempts 8 -IsDefaultPolicy $true").await;
        let got = sq(&l.ok("Get-ActiveSyncMailboxPolicy ZZlegacy --fl").await);
        assert!(got.contains("MaxDevicePasswordFailedAttempts : 8") && got.contains("IsDefault : True"), "{got}");
        assert!(!got.contains("PasswordEnabled : True DevicePasswordEnabled") && !got.contains("AllowGooglePushNotifications"), "{got}");
        // `-DevicePasswordEnabled $false` alone puts the password settings back
        l.ok("Set-ActiveSyncMailboxPolicy ZZlegacy -DevicePasswordEnabled $false").await;
        assert!(sq(&l.ok("Get-ActiveSyncMailboxPolicy ZZlegacy --fl").await).contains("MaxDevicePasswordFailedAttempts : Unlimited"));
        let w = l.warn("Remove-ActiveSyncMailboxPolicy ZZlegacy").await;
        assert!(w.contains("Use the Remove-MobileMailboxPolicy cmdlet instead."), "{w}");
        assert!(l.err("Get-ActiveSyncMailboxPolicy ZZlegacy").await.contains("ZZlegacy"));
    }
}

#[tokio::test]
async fn forwarding_smtp_address_and_mailbox_guid_identity() {
    let l = lab().await;
    l.ok("New-Mailbox -Name alice -UserPrincipalName alice@contoso.com -Password secret1")
        .await;
    l.ok("New-Mailbox -Name bob -UserPrincipalName bob@contoso.com -Password secret1")
        .await;
    l.ok("Set-Mailbox alice -ForwardingSmtpAddress fwd@example.org -DeliverToMailboxAndForward $true")
        .await;
    let out = l
        .ok("Get-Mailbox alice --fl ForwardingSmtpAddress,DeliverToMailboxAndForward")
        .await;
    assert!(out.contains("ForwardingSmtpAddress      : smtp:fwd@example.org"), "{out}");
    assert!(out.contains("DeliverToMailboxAndForward : True"), "{out}");
    assert!(
        l.err("Set-Mailbox alice -ForwardingSmtpAddress 'not an address'")
            .await
            .contains("isn't a valid SMTP address")
    );
    l.ok("Set-Mailbox alice -ForwardingSmtpAddress $null").await;
    let out = l.ok("Get-Mailbox alice --fl ForwardingSmtpAddress").await;
    assert!(!out.contains("smtp:"), "{out}");
    // MailboxIdParameter takes the mailbox GUID.
    let guid = ex_core::ids::mailbox_guid("alice@contoso.com").to_string();
    let out = l.ok(&format!("Get-Mailbox {guid} --fl Name")).await;
    assert!(out.contains("alice"), "{out}");
    // The owner's own scope: another mailbox is not found.
    let snap = l.snap().await;
    let id = |n: &str| snap.accounts().find(|a| a.name() == n).unwrap().id;
    let own = ex_directory::shell::own_mailbox(&l.store, &l.env, id("alice"), Some(&guid))
        .await
        .unwrap();
    assert_eq!(own.id, id("alice"));
    assert_eq!(
        ex_directory::shell::own_mailbox(&l.store, &l.env, id("alice"), Some("bob"))
            .await
            .unwrap_err()
            .0,
        "The operation couldn't be performed because object 'bob' couldn't be found on 'dc1.contoso.com'."
    );
}

/// A fresh organization has only `Default` (lab Get-RemoteDomain of Exchange SE 15.2.2562.57).
#[tokio::test]
async fn remote_domain_default_is_the_fresh_exchange_default() {
    let l = lab().await;
    let t = sq(&l.ok("Get-RemoteDomain").await);
    assert_eq!(t, "Name DomainName AllowedOOFType ---- ---------- -------------- Default * External");
    let o = sq(&l.ok("Get-RemoteDomain Default --fl").await);
    let want = "DomainName : * IsInternal : False TargetDeliveryDomain : False ByteEncoderTypeFor7BitCharsets : Undefined CharacterSet : iso-8859-1 NonMimeCharacterSet : iso-8859-1 AllowedOOFType : External AutoReplyEnabled : False AutoForwardEnabled : False DeliveryReportEnabled : True NDREnabled : True MeetingForwardNotificationEnabled : False ContentType : MimeHtmlText DisplaySenderName : True PreferredInternetCodePageForShiftJis : Undefined RequiredCharsetCoverage : TNEFEnabled : LineWrapSize : Unlimited TrustedMailOutboundEnabled : False TrustedMailInboundEnabled : False UseSimpleDisplayName : False NDRDiagnosticInfoEnabled : True MessageCountThreshold : 2147483647 AdminDisplayName : ExchangeVersion : 0.1 (8.0.535.0) Name : Default DistinguishedName : CN=Default,CN=Internet Message Formats,CN=Global Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,";
    assert!(o.contains(want), "{o}");
    // The rest of the ADObject fields, in the order of the lab's `Get-AcceptedDomain | fl`; the Guid and WhenCreated stay.
    let tail = o.split(" Identity : Default Guid : ").nth(1).unwrap_or_else(|| panic!("{o}"));
    let guid = tail.split(' ').next().unwrap().to_owned();
    assert_eq!(guid.len(), 36, "{o}");
    assert!(tail.contains("/Configuration/Schema/ms-Exch-Domain-Content-Config ObjectClass : {top, msExchDomainContentConfig} WhenChanged : "), "{o}");
    assert!(tail.contains(" OrganizationId : Id : Default OriginatingServer : ") && tail.ends_with("IsValid : True ObjectState : Unchanged"), "{o}");
    let again = sq(&l.ok("Get-RemoteDomain Default --fl").await);
    assert!(again.contains(&format!(" Guid : {guid} ")), "{again}");
    assert!(l.err("Get-RemoteDomain Nobody").await.contains("couldn't be found"));
}

/// `NewRemoteDomain`: the schema defaults (AutoReply, AutoForward, DR, NDR on), duplicates, the wildcard syntax and
/// `RemoveRemoteDomain` refusing the default domain.
#[tokio::test]
async fn new_and_remove_remote_domain() {
    let l = lab().await;
    l.ok("New-RemoteDomain Contoso -DomainName contoso.com").await;
    let o = sq(&l.ok("Get-RemoteDomain Contoso --fl").await);
    for want in [
        "DomainName : contoso.com",
        "CharacterSet : NonMimeCharacterSet :",
        "AutoReplyEnabled : True AutoForwardEnabled : True DeliveryReportEnabled : True NDREnabled : True MeetingForwardNotificationEnabled : False",
        "Name : Contoso",
    ] {
        assert!(o.contains(want), "{o}");
    }
    // `ValidateNoDuplicates`: the domain exists plain or with `*.`.
    for dup in ["contoso.com", "*.contoso.com", "CONTOSO.com"] {
        assert_eq!(l.err(&format!("New-RemoteDomain Dup -DomainName {dup}")).await, "The remote domain contoso.com already exists.");
    }
    l.ok("New-RemoteDomain Sub -DomainName *.eu.contoso.com").await;
    assert_eq!(l.err("New-RemoteDomain Sub -DomainName other.com").await, "Active Directory operation failed on dc1.contoso.com. The object 'CN=Sub,CN=Internet Message Formats,CN=Global Settings,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,DC=contoso,DC=com' already exists.");
    assert!(l.err("New-RemoteDomain Bad -DomainName 'a b.com'").await.contains("\"a b.com\" isn't a valid SMTP domain."));
    assert!(l.err("New-RemoteDomain Bad").await.contains("DomainName"));
    assert!(sq(&l.ok("Get-RemoteDomain").await).contains("Default * External Contoso contoso.com External Sub *.eu.contoso.com External"));
    assert_eq!(sq(&l.ok("Get-RemoteDomain S*").await), "Name DomainName AllowedOOFType ---- ---------- -------------- Sub *.eu.contoso.com External");
    assert_eq!(l.err("Remove-RemoteDomain Default").await, "The default remote domain can't be removed.");
    l.ok("Remove-RemoteDomain Sub -Confirm:$false").await;
    assert!(l.err("Remove-RemoteDomain Sub").await.contains("couldn't be found"));
    assert!(!l.ok("Get-RemoteDomain").await.contains("Sub"));
}

/// `SetRemoteDomain` / `DomainContentConfig`: the settings, their validation and the shared flag bits of
/// AllowedOOFType and IsInternal.
#[tokio::test]
async fn set_remote_domain_settings_and_validation() {
    let l = lab().await;
    l.ok("New-RemoteDomain Contoso -DomainName contoso.com").await;
    l.ok("Set-RemoteDomain Contoso -NDREnabled $false -DeliveryReportEnabled:$false -MeetingForwardNotificationEnabled $true -AutoForwardEnabled $false -CharacterSet UTF-8 -NonMimeCharacterSet iso-8859-2 -ContentType MimeText -LineWrapSize 76 -RequiredCharsetCoverage 50 -TNEFEnabled $true -ByteEncoderTypeFor7BitCharsets UseQP -PreferredInternetCodePageForShiftJis Iso2022Jp -DisplaySenderName $false -UseSimpleDisplayName $true -TrustedMailOutboundEnabled $true -TrustedMailInboundEnabled $true -NDRDiagnosticInfoEnabled $false -MessageCountThreshold 5 -AllowedOOFType ExternalLegacy").await;
    let o = sq(&l.ok("Get-RemoteDomain Contoso --fl").await);
    let want = "ByteEncoderTypeFor7BitCharsets : UseQP CharacterSet : utf-8 NonMimeCharacterSet : iso-8859-2 AllowedOOFType : ExternalLegacy AutoReplyEnabled : True AutoForwardEnabled : False DeliveryReportEnabled : False NDREnabled : False MeetingForwardNotificationEnabled : True ContentType : MimeText DisplaySenderName : False PreferredInternetCodePageForShiftJis : Iso2022Jp RequiredCharsetCoverage : 50 TNEFEnabled : True LineWrapSize : 76 TrustedMailOutboundEnabled : True TrustedMailInboundEnabled : True UseSimpleDisplayName : True NDRDiagnosticInfoEnabled : False MessageCountThreshold : 5";
    assert!(o.contains(want), "{o}");
    l.ok("Set-RemoteDomain Contoso -TNEFEnabled $null -RequiredCharsetCoverage $null -LineWrapSize Unlimited").await;
    let o = sq(&l.ok("Get-RemoteDomain Contoso --fl").await);
    assert!(o.contains("RequiredCharsetCoverage : TNEFEnabled : LineWrapSize : Unlimited"), "{o}");
    // InternalLegacy sets the InternalDomain bit as well; IsInternal alone leaves AllowedOOFType External.
    l.ok("Set-RemoteDomain Contoso -AllowedOOFType InternalLegacy").await;
    let o = sq(&l.ok("Get-RemoteDomain Contoso --fl").await);
    assert!(o.contains("IsInternal : True") && o.contains("AllowedOOFType : InternalLegacy"), "{o}");
    l.ok("Set-RemoteDomain Contoso -AllowedOOFType External -IsInternal $true").await;
    let o = sq(&l.ok("Get-RemoteDomain Contoso --fl").await);
    assert!(o.contains("IsInternal : True") && o.contains("AllowedOOFType : External"), "{o}");
    // Validation.
    assert!(l.err("Set-RemoteDomain Contoso -CharacterSet klingon").await.contains("'klingon' is not a supported value for NonMimeCharacterSet or CharacterSet. Supported values include: big5, din_66003,"));
    assert!(l.err("Set-RemoteDomain Contoso -LineWrapSize 133").await.contains("The valid range is from 1 to 132 or unlimited."));
    assert!(l.err("Set-RemoteDomain Contoso -RequiredCharsetCoverage 101").await.contains("The valid range is from 0 to 100."));
    assert!(l.err("Set-RemoteDomain Contoso -ContentType Nope").await.contains("MimeHtmlText"));
    assert!(l.err("Set-RemoteDomain Nobody -NDREnabled $false").await.contains("couldn't be found"));
    // The Default domain takes the same settings.
    l.ok("Set-RemoteDomain Default -AutoReplyEnabled $true").await;
    assert!(sq(&l.ok("Get-RemoteDomain Default --fl").await).contains("AutoReplyEnabled : True AutoForwardEnabled : False"));
    // Rename.
    l.ok("Set-RemoteDomain Contoso -Name Partner").await;
    assert!(l.ok("Get-RemoteDomain Partner").await.contains("contoso.com"));
    assert!(l.err("Set-RemoteDomain Partner -Name Default").await.contains("already exists"));
}

/// `SetRemoteDomain.InternalValidate` / `InternalProcessRecord`: TargetDeliveryDomain is refused on a wildcard domain
/// and only one domain keeps it.
#[tokio::test]
async fn target_delivery_domain_is_unique_and_not_for_wildcards() {
    let l = lab().await;
    l.ok("New-RemoteDomain A -DomainName a.com").await;
    l.ok("New-RemoteDomain B -DomainName b.com").await;
    l.ok("New-RemoteDomain W -DomainName *.w.com").await;
    assert_eq!(l.err("Set-RemoteDomain W -TargetDeliveryDomain $true").await, "TargetDeliveryDomain can't be set to $true for the remote domain *.w.com, because it has a wildcard character.");
    assert!(l.err("Set-RemoteDomain Default -TargetDeliveryDomain $true").await.contains("wildcard character"));
    l.ok("Set-RemoteDomain A -TargetDeliveryDomain $true").await;
    l.ok("Set-RemoteDomain B -TargetDeliveryDomain $true").await;
    assert!(sq(&l.ok("Get-RemoteDomain A --fl").await).contains("TargetDeliveryDomain : False"));
    assert!(sq(&l.ok("Get-RemoteDomain B --fl").await).contains("TargetDeliveryDomain : True"));
}

#[tokio::test]
async fn external_oof_options_of_a_mailbox() {
    let l = lab().await;
    l.ok("New-Mailbox -Name alice -UserPrincipalName alice@contoso.com -Password secret1").await;
    let out = l.ok("Get-Mailbox alice --fl ExternalOofOptions").await;
    assert!(out.contains("ExternalOofOptions : External"), "{out}");
    l.ok("Set-Mailbox alice -ExternalOofOptions InternalOnly").await;
    let out = l.ok("Get-Mailbox alice --fl ExternalOofOptions").await;
    assert!(out.contains("ExternalOofOptions : InternalOnly"), "{out}");
    assert!(l.err("Set-Mailbox alice -ExternalOofOptions Sometimes").await.contains("ExternalOofOptions"));
    l.ok("Set-Mailbox alice -ExternalOofOptions external").await;
    let out = l.ok("Get-Mailbox alice --fl ExternalOofOptions").await;
    assert!(out.contains("ExternalOofOptions : External"), "{out}");
}

/// A PNG of the size, written to a file the cmdlet reads (`-PictureData` takes a path in this shell).
fn png_file(l: &Lab, name: &str, w: u32, h: u32) -> String {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([20, 120, 220]));
    let path = l.data().join(name);
    img.save_with_format(&path, image::ImageFormat::Png).unwrap();
    path.display().to_string()
}

#[tokio::test]
async fn user_photo_cmdlets_follow_the_upload_flow() {
    let l = lab().await;
    l.store.create_account("alice@contoso.com", "Alice A", None).await.unwrap();
    assert_eq!(l.err("Get-UserPhoto alice@contoso.com").await, "There is no photo stored here.");
    assert_eq!(l.err("Set-UserPhoto alice@contoso.com -Preview").await, "Photo must not be blank.");
    let f = png_file(&l, "a.png", 300, 200);
    // A preview alone is not the photo.
    l.ok(&format!("Set-UserPhoto alice@contoso.com -PictureData {f} -Preview")).await;
    assert!(l.try_run("Get-UserPhoto alice@contoso.com").await.is_err());
    let p = l.ok("Get-UserPhoto alice@contoso.com -Preview").await;
    assert!(p.contains("Thumbprint") && p.contains("PictureData"), "{p}");
    // Cancel throws it away; save then has nothing.
    l.ok("Set-UserPhoto alice@contoso.com -Cancel").await;
    assert!(l.err("Get-UserPhoto alice@contoso.com -Preview").await.contains("no photo"));
    assert_eq!(l.err("Set-UserPhoto alice@contoso.com -Save").await, "No photo with class 'IPM.UserPhoto.Preview' exists.");
    // The plain upload is the preview and the save.
    l.ok(&format!("Set-UserPhoto alice@contoso.com -PictureData {f}")).await;
    let p = l.ok("Get-UserPhoto alice@contoso.com").await;
    assert!(p.contains("255, 216, 255"), "{p}");
    let alice = l.store.account_by_address("alice@contoso.com").await.unwrap().unwrap().id;
    // The 64x64 size is the directory's thumbnailPhoto; no preview is left behind.
    assert!(l.store.photo_ad_thumbnail(alice).await.unwrap().is_some());
    assert!(l.store.photo_thumbprint(alice, true).await.unwrap().is_none() || l.store.photo_thumbprint(alice, false).await.unwrap().is_some());
    // Wrong input.
    assert_eq!(l.err("Set-UserPhoto alice@contoso.com -PictureData aGVsbG8=").await, "The file you chose isn't an image. Please choose a different file.");
    let small = png_file(&l, "s.png", 30, 30);
    assert_eq!(l.err(&format!("Set-UserPhoto alice@contoso.com -PictureData {small}")).await, "The photo doesn't meet the minimum resolution requirement of 48 pixels.");
    // Remove: the thumbprint is 0 (deleted), the record goes with the switch.
    l.ok("Remove-UserPhoto alice@contoso.com -Confirm:$false").await;
    assert!(l.try_run("Get-UserPhoto alice@contoso.com").await.is_err());
    assert_eq!(l.store.photo_thumbprint(alice, false).await.unwrap(), None);
    assert!(l.store.photo_ad_thumbnail(alice).await.unwrap().is_none());
    l.ok("Remove-UserPhoto alice@contoso.com -ClearMailboxPhotoRecord -Confirm:$false").await;
}

// ------------------------------------------------------------------------------------------------ transport rules

/// `Rule.RuleVersion` (`TransportRule.MinimumVersion`): 14.0.0.0, 15.0.2.0 with an activation or expiry date (lab: analysis/live/ecp/bodies/tr10c-getobject*),
/// 15.0.0.0 for a regex predicate, 15.0.5.2 for a domain predicate.
#[tokio::test]
async fn transport_rule_version_is_the_minimum_version_of_its_parts() {
    let l = lab().await;
    let version = |name: &str| format!("Get-TransportRule {name} --fl");
    l.ok("New-TransportRule V1 -SubjectContainsWords invoice -PrependSubject x").await;
    assert!(sq(&l.ok(&version("V1")).await).contains("RuleVersion : 14.0.0.0"));
    l.ok("New-TransportRule V2 -SubjectContainsWords invoice -PrependSubject x -ExpiryDate 2030-01-01").await;
    assert!(sq(&l.ok(&version("V2")).await).contains("RuleVersion : 15.0.2.0"));
    l.ok("New-TransportRule V3 -SubjectMatchesPatterns 'ab+c' -PrependSubject x").await;
    assert!(sq(&l.ok(&version("V3")).await).contains("RuleVersion : 15.0.0.0"));
    l.ok("New-TransportRule V4 -SenderDomainIs example.com -PrependSubject x").await;
    assert!(sq(&l.ok(&version("V4")).await).contains("RuleVersion : 15.0.5.2"));
}

/// `New-TransportRule`: the defaults, the position (`Priority`), the duplicate name, the default table.
#[tokio::test]
async fn new_transport_rule_defaults_and_priority() {
    let l = lab().await;
    l.store.create_account("alice@contoso.com", "alice", None).await.unwrap();
    assert_eq!(sq(&l.ok("Get-TransportRule").await), "");
    let out = l.ok("New-TransportRule R1 -SubjectContainsWords invoice -PrependSubject '[EXT] '").await;
    assert_eq!(sq(&out), "Name Priority RuleErrorAction State ---- -------- --------------- ----- R1 0 Ignore Enabled");
    l.ok("New-TransportRule R2 -SentTo alice@contoso.com -SetSCL 9").await;
    // The new rule goes first: priority 0 moves the others down.
    l.ok("New-TransportRule R0 -FromScope NotInOrganization -SetHeaderName X-Tag -SetHeaderValue ext -Priority 0").await;
    let t = sq(&l.ok("Get-TransportRule").await);
    assert!(t.ends_with("R0 0 Ignore Enabled R1 1 Ignore Enabled R2 2 Ignore Enabled"), "{t}");
    let o = sq(&l.ok("Get-TransportRule R2 --fl").await);
    assert!(o.contains("Name : R2 Priority : 2") && o.contains("State : Enabled Mode : Enforce RuleErrorAction : Ignore SenderAddressLocation : Header"), "{o}");
    assert!(o.contains("SentTo : {alice@contoso.com}") && o.contains("SetSCL : 9"), "{o}");
    // Errors: duplicate name, priority past the end, no action.
    assert_eq!(l.err("New-TransportRule r1 -SetSCL 5").await, "A rule with this name already exists.");
    assert_eq!(l.err("New-TransportRule R9 -SetSCL 5 -Priority 4").await, "The specified rule priority is invalid. Use a value between '0' (highest priority), and '3' (lowest priority).");
    assert_eq!(l.err("New-TransportRule R9 -SubjectContainsWords x").await, "To be valid, all rules have to include at least one action. Please specify an action.");
    assert!(l.err("New-TransportRule R9 -SetSCL 5 -Priority -1").await.contains("The priority should not be negative."));
    assert!(l.err("New-TransportRule '' -SetSCL 5").await.contains("Name"));
}

/// The validation of `NewTransportRule.InternalValidate`, in its order, with Exchange's texts.
#[tokio::test]
async fn new_transport_rule_validation() {
    let l = lab().await;
    assert_eq!(l.err("New-TransportRule A -SetHeaderName X-A").await, "When the SetHeaderName parameter is specified, the following parameters must also be specified: SetHeaderValue.");
    assert_eq!(l.err("New-TransportRule A -HeaderContainsMessageHeader X-A -SetSCL 1").await, "When the HeaderContainsMessageHeader parameter is specified, the following parameters must also be specified: HeaderContainsWords.");
    assert_eq!(l.err("New-TransportRule A -SubjectMatchesPatterns '\\S+abc' -SetSCL 1").await, "The patterns you specified contains prohibited leading or trailing regex characters.");
    assert!(l.err("New-TransportRule A -SubjectMatchesPatterns '(open' -SetSCL 1").await.contains("Cannot process argument transformation on parameter 'SubjectMatchesPatterns'"));
    assert_eq!(l.err("New-TransportRule A -SentTo nobody -SetSCL 1").await, "Couldn't find object \"nobody\". Please make sure that it was spelled correctly or specify a different object.");
    assert_eq!(l.err("New-TransportRule A -SenderDomainIs 'a b' -SetSCL 1").await.split('.').next().unwrap(), "Domain name(s) 'a b' contain(s) invalid characters");
    assert!(l.err("New-TransportRule A -AttachmentExtensionMatchesWords .exe -SetSCL 1").await.contains("predicate contains extension that start with '.': .exe."));
    assert_eq!(l.err("New-TransportRule A -SetSCL 1 -Quarantine $true").await, "A specified parameter isn't valid on a server with the Hub Transport role installed.");
    assert_eq!(l.err("New-TransportRule A -SetSCL 1 -DlpPolicy Pol").await, "Unable to find DLP policy with the following name: 'Pol'.");
    assert_eq!(l.err("New-TransportRule A -SetSCL 1 -HasClassification Secret").await, "Unable to find message classification with the following ID: 'Secret'.");
    // Actions that must be alone; StopRuleProcessing may go with them.
    assert!(l.err("New-TransportRule A -DeleteMessage $true -SetSCL 5").await.starts_with("An action to delete the message was specified"));
    assert!(l.err("New-TransportRule A -RejectMessageReasonText no -PrependSubject x").await.starts_with("An action to reject the message was specified"));
    l.ok("New-TransportRule Del -DeleteMessage $true -StopRuleProcessing $true").await;
    // Reject: the defaults and the status code range.
    // `Utils.IsCustomizedDsnConfigured`: 5.7.1 is always configured (lab: no warning); any other code warns
    let w = l.warn("New-TransportRule Rej -RejectMessageReasonText 'Not here'").await;
    assert!(!w.contains("No custom DSN text"), "{w}");
    let o = sq(&l.ok("Get-TransportRule Rej --fl").await);
    assert!(o.contains("RejectMessageEnhancedStatusCode : 5.7.1 RejectMessageReasonText : Not here"), "{o}");
    assert!(l.err("New-TransportRule Rej2 -RejectMessageEnhancedStatusCode 5.7.2").await.starts_with("The specified enhanced status code '5.7.2' is invalid"));
    let w = l.warn("New-TransportRule Rej3 -RejectMessageEnhancedStatusCode 5.7.900").await;
    assert!(w.contains("No custom DSN text is configured for the enhanced status code '5.7.900'."), "{w}");
    assert!(sq(&l.ok("Get-TransportRule Rej3 --fl").await).contains("RejectMessageReasonText : Delivery not authorized, message refused"));
    // Dates: the expiry must follow the activation; a past expiry warns.
    assert_eq!(l.err("New-TransportRule D -SetSCL 1 -ActivationDate 2030-01-02 -ExpiryDate 2030-01-01").await, "The rule expiry date cannot be the same or before the activation date.");
    let w = l.warn("New-TransportRule D -SetSCL 1 -ExpiryDate 2001-01-01").await;
    assert!(w.contains("The rule expiry date is before the current date. The rule is not active."), "{w}");
    // The disclaimer text is checked for macro names.
    assert_eq!(l.err("New-TransportRule Dis -ApplyHtmlDisclaimerText 'Hi %%Nonsense%%'").await, "The disclaimer text contains an invalid macro name: 'Nonsense'.");
    l.ok("New-TransportRule Dis -ApplyHtmlDisclaimerText 'Regards, %%DisplayName%%'").await;
    let o = sq(&l.ok("Get-TransportRule Dis --fl").await);
    assert!(o.contains("ApplyHtmlDisclaimerLocation : Append ApplyHtmlDisclaimerText : Regards, %%DisplayName%% ApplyHtmlDisclaimerFallbackAction : Wrap"), "{o}");
}

/// `SetTransportRule`, `Enable-` / `Disable-` and `Remove-TransportRule`.
#[tokio::test]
async fn set_enable_disable_remove_transport_rule() {
    let l = lab().await;
    for n in ["A", "B", "C"] {
        l.ok(&format!("New-TransportRule {n} -SubjectContainsWords {n} -SetSCL 5")).await;
    }
    l.ok("Set-TransportRule C -Priority 0 -Comments 'first now' -SubjectContainsWords $null -FromAddressContainsWords spam -Mode Audit -Name C2").await;
    let t = sq(&l.ok("Get-TransportRule").await);
    assert!(t.ends_with("C2 0 Ignore Enabled A 1 Ignore Enabled B 2 Ignore Enabled"), "{t}");
    let o = sq(&l.ok("Get-TransportRule C2 --fl").await);
    assert!(o.contains("Comments : first now") && o.contains("Mode : Audit") && o.contains("FromAddressContainsWords : {spam}"), "{o}");
    assert!(!o.contains("SubjectContainsWords : {C}"), "{o}");
    assert_eq!(l.err("Set-TransportRule B -Priority 3").await, "The specified rule priority is invalid. Use a value between '0' (highest priority), and '3' (lowest priority).");
    assert_eq!(l.err("Set-TransportRule B -Name a").await, "A rule with this name already exists.");
    assert_eq!(l.err("Set-TransportRule B -SetSCL $null").await, "To be valid, all rules have to include at least one action. Please specify an action.");
    assert_eq!(l.err("Set-TransportRule Nope -Priority 0").await, "The operation couldn't be performed because object 'Nope' couldn't be found on 'dc1.contoso.com'.");
    l.ok("Disable-TransportRule A -Confirm:$false").await;
    assert!(sq(&l.ok("Get-TransportRule").await).contains("A 1 Ignore Disabled"));
    assert_eq!(sq(&l.ok("Get-TransportRule -State Disabled").await), "Name Priority RuleErrorAction State ---- -------- --------------- ----- A 1 Ignore Disabled");
    l.ok("Enable-TransportRule A").await;
    l.ok("Remove-TransportRule A -Confirm:$false").await;
    assert!(l.err("Remove-TransportRule A").await.contains("couldn't be found"));
    let t = sq(&l.ok("Get-TransportRule").await);
    assert!(t.ends_with("C2 0 Ignore Enabled B 1 Ignore Enabled"), "{t}");
}

#[tokio::test]
async fn mailbox_statistics_last_logon_and_the_never_logged_on_warning() {
    let l = lab().await;
    l.ok("New-Mailbox -Name ann -UserPrincipalName ann@contoso.com -Password secret1").await;
    let (o, w) = l.try_run("Get-MailboxStatistics ann").await.unwrap();
    assert!(o.trim().is_empty(), "{o}");
    let guid = ex_core::ids::mailbox_guid("ann@contoso.com");
    assert!(
        w.contains(&format!("The user hasn't logged on to mailbox 'ann' ('{guid}'), so there is no data to return. After the user logs on, this warning will no longer appear.")),
        "{w}"
    );
    // Listing without an Identity leaves the mailbox out silently.
    let (o, w) = l.try_run("Get-MailboxStatistics -Database 'Mailbox Database 1009832133'").await.unwrap_or_default();
    assert!(!o.contains("ann") && !w.contains("hasn't logged on"), "{o} {w}");
    let id = l.id("ann@contoso.com").await;
    let t = chrono::Utc.with_ymd_and_hms(2026, 12, 22, 10, 10, 20).unwrap();
    l.store.record_logon_at(id, t).await.unwrap();
    let local = |t: chrono::DateTime<chrono::Utc>| t.with_timezone(&chrono::Local).format("%-m/%-d/%Y %-I:%M:%S %p").to_string();
    let s = sq(&l.ok("Get-MailboxStatistics ann --fl DisplayName,LastLogoffTime,LastLogonTime").await);
    assert_eq!(s, format!("DisplayName : ann LastLogoffTime : LastLogonTime : {}", local(t)), "{s}");
    let t2 = t + chrono::Duration::seconds(90);
    l.store.record_logoff_at(id, t2).await.unwrap();
    let s = sq(&l.ok("Get-MailboxStatistics ann --fl LastLogoffTime,LastLogonTime").await);
    assert_eq!(s, format!("LastLogoffTime : {} LastLogonTime : {}", local(t2), local(t)), "{s}");
}

#[tokio::test]
async fn regional_and_message_configuration_use_the_owa_user_options() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw").await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw").await;
    // Defaults (lab: GetMailboxRegionalConfiguration of a mailbox that never chose)
    let o = sq(&l.ok("Get-MailboxRegionalConfiguration Ann --fl DateFormat,Language,TimeFormat,TimeZone,DefaultFolderNameMatchingUserLanguage,ObjectState").await);
    assert_eq!(o, "DateFormat : M/d/yyyy Language : en-US TimeFormat : h:mm tt TimeZone : UTC DefaultFolderNameMatchingUserLanguage : False ObjectState : New", "{o}");
    // The errors of the lab: the date error comes first, the formats are listed, nothing is saved
    let e = l.err("Set-MailboxRegionalConfiguration Ann -Language de-DE -DateFormat bogus").await;
    assert!(e.contains("DateFormat \"bogus\" isn't valid for current language setting \"de-DE\". Valid formats include \"dd.MM.yyyy, dd.MM.yy, yyyy-MM-dd, dd. MMM. yyyy\"."), "{e}");
    let e = l.err("Set-MailboxRegionalConfiguration Ann -TimeZone 'No Such Zone'").await;
    assert!(e.contains("The time zone specified is not valid."), "{e}");
    let e = l.err("Get-MailboxRegionalConfiguration nobody").await;
    assert!(e.contains("The specified mailbox \"nobody\" doesn't exist."), "{e}");
    l.ok("Set-MailboxRegionalConfiguration Ann -Language de-DE -DateFormat dd.MM.yyyy -TimeFormat HH:mm -TimeZone 'W. Europe Standard Time'").await;
    let o = sq(&l.ok("Get-MailboxRegionalConfiguration Ann --fl DateFormat,Language,TimeFormat,TimeZone").await);
    assert_eq!(o, "DateFormat : dd.MM.yyyy Language : de-DE TimeFormat : HH:mm TimeZone : W. Europe Standard Time", "{o}");
    // the values are the entries OWA's options read: the dictionary of the mailbox, and only Ann's
    let id = l.id("ann@contoso.com").await;
    let root = l.store.folder_by_role(id, ex_store::FolderRole::Root).await.unwrap();
    let cfg = l.store.get_config(id, &format!("userconfig.{}.OWA.UserOptions", root.id)).await.unwrap().unwrap();
    assert!(cfg["dictionary"].to_string().contains("W. Europe Standard Time"));
    let o = sq(&l.ok("Get-MailboxRegionalConfiguration Bob --fl Language,TimeZone").await);
    assert_eq!(o, "Language : en-US TimeZone : UTC", "{o}");

    // message configuration: defaults, then values
    let o = sq(&l.ok("Get-MailboxMessageConfiguration Ann --fl AfterMoveOrDeleteBehavior,DefaultFontSize,DefaultFontColor,ConversationSortOrder,GlobalReadingPanePosition,KeyboardShortcutsMode,ObjectState").await);
    assert_eq!(o, "AfterMoveOrDeleteBehavior : OpenNextItem DefaultFontSize : 3 DefaultFontColor : #000000 ConversationSortOrder : ChronologicalNewestOnTop GlobalReadingPanePosition : Right KeyboardShortcutsMode : Owa ObjectState : Unchanged", "{o}");
    let e = l.err("Set-MailboxMessageConfiguration Ann -DefaultFontSize 100").await;
    assert!(e.contains("Exception setting \"DefaultFontSize\": \"The property, (100), is out of range. The valid range is from 1 to 72.\""), "{e}");
    let e = l.err("Set-MailboxMessageConfiguration Ann -DefaultFontColor zz").await;
    assert!(e.contains("Property expression \"zz\" isn't valid."), "{e}");
    let e = l.err("Set-MailboxMessageConfiguration Ann -DefaultFormat Bogus").await;
    assert!(e.contains("MailFormat") && e.contains("Html, PlainText"), "{e}");
    l.ok("Set-MailboxMessageConfiguration Ann -DefaultFontSize 12 -DefaultFormat PlainText -GlobalReadingPanePosition Bottom -AlwaysShowBcc $true -DefaultFontColor #ff0000").await;
    let o = sq(&l.ok("Get-MailboxMessageConfiguration Ann --fl DefaultFontSize,DefaultFormat,GlobalReadingPanePosition,AlwaysShowBcc,DefaultFontColor").await);
    assert_eq!(o, "DefaultFontSize : 12 DefaultFormat : PlainText GlobalReadingPanePosition : Bottom AlwaysShowBcc : True DefaultFontColor : #ff0000", "{o}");
    // stored the way OWA reads them: enumerations as Integer32
    let cfg = l.store.get_config(id, &format!("userconfig.{}.OWA.UserOptions", root.id)).await.unwrap().unwrap().to_string();
    assert!(cfg.contains("composemarkup") && cfg.contains("\"Integer32\""), "{cfg}");
    let o = sq(&l.ok("Get-MailboxMessageConfiguration Bob --fl DefaultFontSize,DefaultFormat").await);
    assert_eq!(o, "DefaultFontSize : 3 DefaultFormat : Html", "{o}");
}

#[tokio::test]
async fn message_signature_is_sanitized_and_its_text_derived_like_the_lab() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw").await;
    l.ok("Set-MailboxMessageConfiguration Ann -SignatureHtml '<div onclick=\"x()\" style=\"color:red;background:url(http://e/x.png);behavior:url(a.htc)\">Hi <b>there</b><script>alert(1)</script></div><p>Para two</p>'").await;
    let o = sq(&l.ok("Get-MailboxMessageConfiguration Ann --fl SignatureHtml,SignatureText").await);
    assert!(o.contains("<html> <body> <div style=\"color:red\">Hi <b>there</b></div><p>Para two</p> </body> </html>"), "{o:?}");
    assert!(!o.contains("script") && !o.contains("onclick") && !o.contains("url(") && !o.contains("behavior"), "{o:?}");
    assert!(o.ends_with("SignatureText : Hi there Para two"), "{o:?}");
    // a text alone gives the HTML
    l.ok("Set-MailboxMessageConfiguration Ann -SignatureText 'line1 <b>x</b> & y'").await;
    let o = l.ok("Get-MailboxMessageConfiguration Ann --fl SignatureHtml").await;
    assert!(o.contains("<div class=\"PlainText\">line1 &lt;b&gt;x&lt;/b&gt; &amp; y</div>"), "{o:?}");
    // both: the text stays the one that was given
    l.ok("Set-MailboxMessageConfiguration Ann -SignatureHtml '<b>both</b><script>1</script>' -SignatureText mine").await;
    let o = l.ok("Get-MailboxMessageConfiguration Ann --fl SignatureHtml,SignatureText").await;
    assert!(o.contains("<b>both</b>") && !o.contains("script") && o.contains("mine"), "{o:?}");
    // cleared
    l.ok("Set-MailboxMessageConfiguration Ann -SignatureHtml $null").await;
    let o = sq(&l.ok("Get-MailboxMessageConfiguration Ann --fl SignatureHtml,SignatureText").await);
    assert_eq!(o, "SignatureHtml : SignatureText :", "{o:?}");
}

#[tokio::test]
async fn calendar_configuration_matches_the_lab() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw").await;
    l.ok("New-Mailbox -Name Bob -UserPrincipalName bob@contoso.com -Password pw").await;
    // Defaults of a mailbox without working hours (lab ZZecp12f): Pacific Standard Time, Monday to Friday
    let o = sq(&l.ok("Get-MailboxCalendarConfiguration Ann --fl WorkDays,WorkingHoursStartTime,WorkingHoursEndTime,WorkingHoursTimeZone,WeekStartDay,FirstWeekOfYear,TimeIncrement,DefaultReminderTime,WeatherEnabled,DefaultMeetingDuration,DailyAgendaMailSchedule,LocalEventsEnabled,ObjectState").await);
    assert_eq!(
        o,
        "WorkDays : Weekdays WorkingHoursStartTime : 08:00:00 WorkingHoursEndTime : 17:00:00 WorkingHoursTimeZone : Pacific Standard Time WeekStartDay : Sunday FirstWeekOfYear : FirstDay TimeIncrement : ThirtyMinutes DefaultReminderTime : 00:15:00 WeatherEnabled : FirstRun DefaultMeetingDuration : 30 DailyAgendaMailSchedule : Default LocalEventsEnabled : FirstRun ObjectState : New",
        "{o}"
    );
    // the errors of the lab
    let e = l.err("Get-MailboxCalendarConfiguration nobody").await;
    assert!(e.contains("The specified mailbox \"nobody\" doesn't exist."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -DefaultMeetingDuration -1").await;
    assert!(e.contains("Exception setting \"DefaultMeetingDuration\": \"The default meeting duration can't be set to fewer than zero minutes.\""), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -DefaultReminderTime -00:05:00").await;
    assert!(e.contains("The value \"-00:05:00\" is invalid. The calendar reminder time can't be a negative number."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -DefaultReminderTime 00:00:30").await;
    assert!(e.contains("The value \"00:00:30\" is invalid. The calendar reminder time shouldn't include seconds or milliseconds."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WorkingHoursStartTime 24:00:00").await;
    assert!(e.contains("The property, (24.00:00:00), is out of range. The valid range is from 00:00:00 to 23:59:59.9999999."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WorkingHoursEndTime 07:00:00").await;
    assert!(e.contains("The end time that you entered occurs before the start time. The start time must occur before the end time."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WorkingHoursTimeZone Nowhere").await;
    assert!(e.contains("Cannot convert value \"Nowhere\" to type \"Microsoft.Exchange.Data.Storage.Management.ExTimeZoneValue\". Error: \"The time zone specified is not valid.\""), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WorkDays Funday").await;
    assert!(e.contains("Unable to match the identifier name Funday to a valid enumerator name") && e.contains("None, Sunday, Monday, Tuesday, Wednesday, Thursday, Friday, Weekdays, Saturday, WeekendDays, AllDays"), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WorkDays 200").await;
    assert!(e.contains("due to enumeration values that are not valid") && e.contains("\"None,Sunday,Monday,"), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WeekStartDay 9").await;
    assert!(e.contains("\"Sunday,Monday,Tuesday,Wednesday,Thursday,Friday,Saturday\""), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -TimeIncrement 20").await;
    assert!(e.contains("\"FifteenMinutes,ThirtyMinutes\""), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -FirstWeekOfYear LegacyNotSet").await;
    assert!(e.contains("\"LegacyNotSet\" isn't a valid value for the \"FirstWeekOfYear\" parameter. The allowed values are: FirstDay, FirstFourDayWeek, FirstFullWeek."), "{e}");
    let e = l.err("Set-MailboxCalendarConfiguration Ann -WeatherEnabled Enabled").await;
    assert!(e.contains("WeatherEnabled"), "{e}");
    // nothing above changed anything
    let o = sq(&l.ok("Get-MailboxCalendarConfiguration Ann --fl WorkingHoursEndTime,DefaultMeetingDuration").await);
    assert_eq!(o, "WorkingHoursEndTime : 17:00:00 DefaultMeetingDuration : 30", "{o}");

    l.ok("Set-MailboxCalendarConfiguration Ann -WorkDays Monday,Wednesday -WorkingHoursStartTime 09:30:15 -WorkingHoursEndTime 18:00:00 -WorkingHoursTimeZone 'W. Europe Standard Time' -WeekStartDay Monday -FirstWeekOfYear FirstFullWeek -TimeIncrement 15 -ShowWeekNumbers $true -RemindersEnabled $false -DefaultReminderTime 1.02:00:00 -DefaultMeetingDuration 100000 -DailyAgendaMailSchedule PM").await;
    let o = sq(&l.ok("Get-MailboxCalendarConfiguration Ann --fl WorkDays,WorkingHoursStartTime,WorkingHoursEndTime,WorkingHoursTimeZone,WeekStartDay,FirstWeekOfYear,TimeIncrement,ShowWeekNumbers,RemindersEnabled,ReminderSoundEnabled,DefaultReminderTime,DefaultMeetingDuration,DailyAgendaMailSchedule").await);
    assert_eq!(
        o,
        "WorkDays : Monday, Wednesday WorkingHoursStartTime : 09:30:00 WorkingHoursEndTime : 18:00:00 WorkingHoursTimeZone : W. Europe Standard Time WeekStartDay : Monday FirstWeekOfYear : FirstFullWeek TimeIncrement : FifteenMinutes ShowWeekNumbers : True RemindersEnabled : False ReminderSoundEnabled : True DefaultReminderTime : 1.02:00:00 DefaultMeetingDuration : 100000 DailyAgendaMailSchedule : PM",
        "{o}"
    );
    // flags text of `Enum.ToString`
    l.ok("Set-MailboxCalendarConfiguration Ann -WorkDays 127").await;
    assert_eq!(sq(&l.ok("Get-MailboxCalendarConfiguration Ann --fl WorkDays").await), "WorkDays : AllDays");
    l.ok("Set-MailboxCalendarConfiguration Ann -WorkDays None").await;
    assert_eq!(sq(&l.ok("Get-MailboxCalendarConfiguration Ann --fl WorkDays").await), "WorkDays : None");
    // the values are OWA's: the dictionary entries, the Calendar folder's configuration and the WorkHours message
    let id = l.id("ann@contoso.com").await;
    let dict = ex_store::userconfig::mailbox_option_entries(&l.store, id).await.unwrap();
    assert!(dict.iter().any(|(k, v)| k == "hourincrement" && v["values"][0] == "15" && v["type"] == "Integer32"), "{dict:?}");
    let cal = ex_store::userconfig::folder_config_entries(&l.store, id, ex_store::FolderRole::Calendar, "Calendar").await.unwrap();
    assert!(cal.iter().any(|(k, v)| k == "piRemindDefault" && v["values"][0] == "1560"), "{cal:?}");
    assert_eq!(l.store.working_hours(id).await.unwrap().time_zone.name, "W. Europe Standard Time");
    // another mailbox is untouched
    let o = sq(&l.ok("Get-MailboxCalendarConfiguration Bob --fl WorkDays,DefaultMeetingDuration,DefaultReminderTime,TimeIncrement").await);
    assert_eq!(o, "WorkDays : Weekdays DefaultMeetingDuration : 30 DefaultReminderTime : 00:15:00 TimeIncrement : ThirtyMinutes", "{o}");
}

/// Exchange (lab, 2026-12-23): `Set-User -City ''` clears the value (a plain string parameter takes the empty text), `-Manager ''`, `-CountryOrRegion ''`,
/// `-DisplayName ''` and `-Name ''` of a `Set-` cmdlet are refused with the converter's or validator's own text, a mandatory parameter keeps PowerShell's.
#[tokio::test]
async fn an_empty_text_clears_a_plain_string_parameter() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Ann -UserPrincipalName ann@contoso.com -Password pw").await;
    l.ok("Set-User Ann -City Berlin -Notes hi -WebPage http://a.test").await;
    let u = sq(&l.ok("Get-User Ann --fl City,Notes,WebPage").await);
    assert!(u.contains("City : Berlin") && u.contains("WebPage : http://a.test"), "{u}");
    l.ok("Set-User Ann -City '' -Notes '' -WebPage ''").await;
    let u = sq(&l.ok("Get-User Ann --fl City,Notes,WebPage").await);
    assert!(u.contains("City :") && !u.contains("Berlin") && !u.contains("hi") && !u.contains("a.test"), "{u}");
    assert!(l.err("Set-User Ann -CountryOrRegion ''").await.ends_with("Error: \"Value cannot be null.\r\nParameter name: name\""));
    assert_eq!(l.err("Set-User Ann -DisplayName ''").await, "Cannot bind parameter 'DisplayName' to the target. Exception setting \"DisplayName\": \"The property DisplayName can't be empty.\"");
    assert!(l.err("Set-User Ann -Manager ''").await.contains("UserContactIdParameter can't be empty"));
    assert_eq!(l.err("New-Mailbox -Shared -Name ''").await, "Cannot bind argument to parameter 'Name' because it is an empty string.");
}

/// `-Filter` and the type parameters also narrow what `-Identity` finds (lab: `Get-Recipient`, `Get-Mailbox`, `Get-User`,
/// `Get-DistributionGroup` answer "couldn't be found" when the named object does not match).
#[tokio::test]
async fn identity_lookups_honour_the_filter() {
    let l = lab().await;
    l.ok("New-Mailbox -Name Alice -UserPrincipalName alice@contoso.com -Password Passw0rd!").await;
    l.ok("New-MailContact -Name Carl -ExternalEmailAddress carl@example.org").await;
    l.ok("New-DistributionGroup -Name Team").await;
    for (cmd, who) in [
        ("Get-Recipient", "Alice"),
        ("Get-Mailbox", "Alice"),
        ("Get-User", "Alice"),
        ("Get-CASMailbox", "Alice"),
        ("Get-MailContact", "Carl"),
        ("Get-DistributionGroup", "Team"),
        ("Get-Group", "Team"),
    ] {
        let hit = l.ok(&format!("{cmd} -Identity {who} -Filter \"Name -eq '{who}'\"")).await;
        assert!(hit.contains(who), "{cmd}: {hit}");
        let e = l.err(&format!("{cmd} -Identity {who} -Filter \"Name -eq 'ZZnone'\"")).await;
        assert!(e.contains(&format!("object '{who}' couldn't be found")), "{cmd}: {e}");
    }
    for line in [
        "Get-Recipient -Identity Alice -RecipientType MailContact",
        "Get-Recipient -Identity Alice -RecipientTypeDetails MailContact",
        "Get-Mailbox -Identity Alice -RecipientTypeDetails RoomMailbox",
    ] {
        let e = l.err(line).await;
        assert!(e.contains("object 'Alice' couldn't be found"), "{line}: {e}");
    }
}

/// Lab: every cmdlet with `-Filter` refuses an empty one in the same words.
#[tokio::test]
async fn an_empty_filter_is_refused() {
    let l = lab().await;
    for cmd in ["Get-Recipient", "Get-Mailbox", "Get-User", "Get-Contact", "Get-MailContact", "Get-MailUser", "Get-Group", "Get-DistributionGroup", "Get-DynamicDistributionGroup", "Get-CASMailbox", "Get-MailPublicFolder", "Get-SecurityPrincipal", "Get-MobileDevice", "Get-Queue", "Get-Message", "Get-RoleGroup", "Retry-Queue", "Suspend-Message"] {
        let e = l.err(&format!("{cmd} -Filter ''")).await;
        assert!(e.starts_with("Cannot validate argument on parameter 'Filter'. The argument is null or empty."), "{cmd}: {e}");
    }
}
