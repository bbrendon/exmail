//! Every parameter of every command exists on the real cmdlet (names captured from an Exchange SE server with
//! `(Get-Command <cmdlet>).Parameters.Keys`), so scripts written for the Exchange Management Shell bind the same way.

use std::collections::BTreeMap;

#[test]
fn parameters_exist_on_the_exchange_cmdlets() {
    let mut real: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../data/exchange-cmdlet-parameters.json")).unwrap();
    // Cmdlets not captured from the server yet: the parameters read from the decompiled task classes
    // (the `[Parameter]` properties of the task and of the object it sets).
    let decompiled: BTreeMap<String, Vec<String>> = serde_json::from_str(include_str!(
        "../data/exchange-cmdlet-parameters-decompiled.json"
    ))
    .unwrap();
    real.extend(decompiled);
    // Exchange Server does not have these. The parameters are those of the cmdlets' pages on Microsoft Learn (Exchange Online).
    for (cmdlet, params) in [
        ("Get-AntiPhishPolicy", "Identity"),
        ("Set-AntiPhishPolicy", "Identity,AdminDisplayName,DmarcQuarantineAction,DmarcRejectAction,Enabled,HonorDmarcPolicy"),
        ("Get-DkimSigningConfig", "Identity"),
        ("New-DkimSigningConfig", "DomainName,Enabled,AdminDisplayName,BodyCanonicalization,HeaderCanonicalization,KeySize"),
        ("Rotate-DkimSigningConfig", "Identity,KeySize"),
        ("Set-DkimSigningConfig", "Identity,AdminDisplayName,BodyCanonicalization,Enabled,HeaderCanonicalization,PublishTxtRecords"),
        // Exchange Server has the first two (Microsoft Learn); -Acme and the other two cmdlets are ours, for what Exchange cannot do.
        ("Get-ExchangeCertificate", "Identity,Thumbprint,DomainController,DomainName,Instance,Server"),
        ("New-ExchangeCertificate", "Acme,Force"),
        ("Get-AcmeConfig", ""),
        ("Set-AcmeConfig", "AcceptTermsOfService,ContactEmail,DirectoryUrl,DomainName,Enabled,Force,HttpListen,RootCertificateFile"),
    ] {
        real.insert(cmdlet.into(), params.split(',').map(str::to_owned).collect());
    }
    // Ours, on no page of Microsoft.
    real.get_mut("Rotate-DkimSigningConfig").unwrap().push("Force".into());
    let common = [
        "Confirm",
        "WhatIf",
        "ErrorAction",
        "WarningAction",
        "Verbose",
        "Debug",
        "DomainController",
    ];
    let mut bad = Vec::new();
    for (cmdlet, params) in ex_directory::shell::parameter_names() {
        let Some(real) = real.get(cmdlet) else {
            bad.push(format!("{cmdlet}: not in the capture"));
            continue;
        };
        for p in params {
            if !common.contains(&p) && !real.iter().any(|r| r == p) {
                bad.push(format!("{cmdlet} -{p}"));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "parameters the real cmdlets do not have:\n{}",
        bad.join("\n")
    );
}
