//! The Exchange RBAC model: management roles and their role entries, role groups, role assignment policies, and the role
//! assignments that connect them to users. The evaluator is in [`crate::rbac_query`].
//!
//!
//! What lives where (analysis/99-rbac-trace.md section 2):
//! * the built-in role groups, their assignments and the default policy are computed from the tables, not stored: an
//!   installation of exmail starts with them and with no members, so nobody is an administrator until a cmdlet says so;
//! * everything an operator changes is one JSON value under `dir_meta` key [`STATE_KEY`] ([`State`]): the members and
//!   `ManagedBy` of role groups, custom role groups, the assignments of other roles and assignees, built-in assignments
//!   that were removed, policies and the policy of a mailbox;
//! * the `ApplicationImpersonation` assignments of users and security groups stay in the key of [`crate::rbac`], which the
//!   EWS impersonation check reads (an older build must keep understanding that key).

use crate::rbac::{self, Assignee, Delegation, RoleAssignment, WriteScope};
use crate::snapshot::Snapshot;
use ex_store::{Loaded, Shape};
use ex_store::{Member, Store};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use crate::rbac_data::{RAP_ROLE_TYPES, ROLES, ROLE_GROUPS, ROLE_TYPE_NAMES, SCOPES};

pub const STATE_KEY: &str = "rbac_v2";
/// The name of the default role assignment policy.
pub const DEFAULT_POLICY: &str = "Default Role Assignment Policy";
pub const DEFAULT_POLICY_DESCRIPTION: &str = "This policy grants end users the permission to set their options in Outlook on the web and perform other self-administration tasks.";
/// The snap-in a query without one means.
pub const DEFAULT_SNAPIN: &str = "Microsoft.Exchange.Management.PowerShell.E2010";
/// The role types of end-user roles that exist in an Enterprise installation (the lab: `Get-ManagementRole`, `IsEndUserRole`).
pub const END_USER_ROLE_TYPES: &[&str] = &[
    "MyBaseOptions", "MyContactInformation", "MyCustomApps", "MyDiagnostics", "MyDistributionGroupMembership", "MyDistributionGroups",
    "MyFacebookEnabled", "MyLinkedInEnabled", "MyMailSubscriptions", "MyMailboxDelegation", "MyMarketplaceApps", "MyOptions",
    "MyProfileInformation", "MyReadWriteMailboxApps", "MyRetentionPolicies", "MyTeamMailboxes", "MyTextMessaging", "MyVoiceMail",
];

/// Role types the table assigns to a role group that the lab's installation does not (checked against `Get-ManagementRoleAssignment`
/// of the lab: no assignment of `Reset Password` exists there, though `Enterprise_RoleGroupDefinition` lists a
/// `DelegatingOrgWide` one for Organization Management; the reason is not in the decompiled installer).
pub const NOT_INSTALLED: &[&str] = &["ResetPassword"];

/// Bounds for the stored lists (a damaged value must not grow without limit).
pub const MAX_GROUPS: usize = 1000;
pub const MAX_ASSIGNMENTS: usize = 5000;
pub const MAX_MEMBERS: usize = 20000;
pub const MAX_NAME: usize = 64;

// ---- generated table shapes

#[derive(Debug, PartialEq, Eq)]
pub struct RoleEntryDef {
    pub snapin: &'static str,
    pub cmdlet: &'static str,
    /// The parameters the entry allows, without the common parameters.
    pub params: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RoleDef {
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub role_type: &'static str,
    /// The entries Exchange Server gives the role; [`RoleDef::all_entries`] has ours too.
    pub entries: &'static [RoleEntryDef],
}

/// Entries for cmdlets that Exchange Server does not have, by role type. The generated table cannot have them, and without
/// an entry a cmdlet is refused to everybody but the local operator. That "Transport Hygiene" holds the DKIM and anti-phish cmdlets is the
/// choice of this server: no source at hand says which role holds them in Exchange Online. The same goes for the cmdlets of the
/// certificates: the generated table gives "Exchange Server Certificates" only Get-ExchangeServer, and the ACME cmdlets are ours.
const OWN_ENTRIES: &[(&str, &[RoleEntryDef])] = &[(
    "ExchangeServerCertificates",
    &[
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Get-AcmeConfig", params: "" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Get-ExchangeCertificate", params: "DomainName,Identity,Server,Thumbprint" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "New-ExchangeCertificate", params: "Acme,Force" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Set-AcmeConfig", params: "AcceptTermsOfService,ContactEmail,DirectoryUrl,DomainName,Enabled,Force,HttpListen,RootCertificateFile" },
    ],
), (
    "TransportHygiene",
    &[
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Get-AntiPhishPolicy", params: "Identity" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Set-AntiPhishPolicy", params: "AdminDisplayName,DmarcQuarantineAction,DmarcRejectAction,Enabled,HonorDmarcPolicy,Identity" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Get-DkimSigningConfig", params: "Identity" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "New-DkimSigningConfig", params: "AdminDisplayName,BodyCanonicalization,DomainName,Enabled,HeaderCanonicalization,KeySize" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Rotate-DkimSigningConfig", params: "Force,Identity,KeySize" },
        RoleEntryDef { snapin: DEFAULT_SNAPIN, cmdlet: "Set-DkimSigningConfig", params: "AdminDisplayName,BodyCanonicalization,Enabled,HeaderCanonicalization,Identity" },
    ],
)];

pub struct ScopeDef {
    pub role_type: &'static str,
    pub recipient_read: &'static str,
    pub recipient_write: &'static str,
    pub config_read: &'static str,
    pub config_write: &'static str,
}

pub struct RoleGroupDef {
    pub name: &'static str,
    pub description: &'static str,
    /// `(RoleType, RoleAssignmentDelegationType)` rows of `Enterprise_RoleGroupDefinition`.
    pub roles: &'static [(&'static str, &'static str)],
}

impl RoleDef {
    /// The entries of the role with those of [`OWN_ENTRIES`].
    pub fn all_entries(&self) -> impl Iterator<Item = &'static RoleEntryDef> {
        let own = OWN_ENTRIES.iter().find(|(t, _)| *t == self.role_type).map_or(&[][..], |(_, e)| e);
        self.entries.iter().chain(own)
    }
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }
    pub fn is_end_user(&self) -> bool {
        is_end_user_role_type(self.role_type)
    }
    /// The implicit scopes of the role.
    pub fn scopes(&self) -> Scopes {
        SCOPES
            .iter()
            .find(|s| s.role_type == self.role_type)
            .map(|s| Scopes {
                recipient_read: ScopeType::parse(s.recipient_read),
                recipient_write: ScopeType::parse(s.recipient_write),
                config_read: ScopeType::parse(s.config_read),
                config_write: ScopeType::parse(s.config_write),
            })
            .unwrap_or(Scopes::NOT_APPLICABLE)
    }
}

pub fn is_end_user_role_type(t: &str) -> bool {
    END_USER_ROLE_TYPES.contains(&t)
}

/// `ExchangeRole.IsAdminRole`: every role type that is not an end-user one.
pub fn is_admin_role_type(t: &str) -> bool {
    !is_end_user_role_type(t)
}

pub fn role_by_name(name: &str) -> Option<&'static RoleDef> {
    ROLES.iter().find(|r| r.name.eq_ignore_ascii_case(name.trim()))
}

/// The role a role type names: the root role of that type (`InstallCannedRbacRoleAssignments` assigns roles by type).
pub fn root_role_of_type(role_type: &str) -> Option<&'static RoleDef> {
    ROLES.iter().find(|r| r.is_root() && r.role_type == role_type)
}

// ---- scopes

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScopeType {
    None,
    NotApplicable,
    Organization,
    OrganizationConfig,
    Self_,
    MyGAL,
    MyDirectReports,
    MyDistributionGroups,
    MyExecutive,
    MailboxICanDelegate,
    OU,
    CustomRecipientScope,
    ExclusiveRecipientScope,
    CustomConfigScope,
    ExclusiveConfigScope,
}

impl ScopeType {
    pub fn parse(s: &str) -> ScopeType {
        match s {
            "Organization" => ScopeType::Organization,
            "OrganizationConfig" => ScopeType::OrganizationConfig,
            "Self" => ScopeType::Self_,
            "MyGAL" => ScopeType::MyGAL,
            "MyDirectReports" => ScopeType::MyDirectReports,
            "MyDistributionGroups" => ScopeType::MyDistributionGroups,
            "MyExecutive" => ScopeType::MyExecutive,
            "MailboxICanDelegate" => ScopeType::MailboxICanDelegate,
            "OU" => ScopeType::OU,
            "CustomRecipientScope" => ScopeType::CustomRecipientScope,
            "ExclusiveRecipientScope" => ScopeType::ExclusiveRecipientScope,
            "CustomConfigScope" => ScopeType::CustomConfigScope,
            "ExclusiveConfigScope" => ScopeType::ExclusiveConfigScope,
            "NotApplicable" => ScopeType::NotApplicable,
            _ => ScopeType::None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ScopeType::None => "None",
            ScopeType::NotApplicable => "NotApplicable",
            ScopeType::Organization => "Organization",
            ScopeType::OrganizationConfig => "OrganizationConfig",
            ScopeType::Self_ => "Self",
            ScopeType::MyGAL => "MyGAL",
            ScopeType::MyDirectReports => "MyDirectReports",
            ScopeType::MyDistributionGroups => "MyDistributionGroups",
            ScopeType::MyExecutive => "MyExecutive",
            ScopeType::MailboxICanDelegate => "MailboxICanDelegate",
            ScopeType::OU => "OU",
            ScopeType::CustomRecipientScope => "CustomRecipientScope",
            ScopeType::ExclusiveRecipientScope => "ExclusiveRecipientScope",
            ScopeType::CustomConfigScope => "CustomConfigScope",
            ScopeType::ExclusiveConfigScope => "ExclusiveConfigScope",
        }
    }

    pub fn is_smaller(self, b: ScopeType) -> bool {
        use ScopeType::*;
        match self {
            None => b != None,
            NotApplicable | Organization | OrganizationConfig => false,
            OU | CustomRecipientScope | ExclusiveRecipientScope => b == Organization,
            MyGAL => b == Organization,
            Self_ | MyDirectReports | MyDistributionGroups | MyExecutive | MailboxICanDelegate => b == Organization || b == MyGAL,
            CustomConfigScope | ExclusiveConfigScope => b == OrganizationConfig,
        }
    }

    pub fn is_smaller_or_equal(self, b: ScopeType) -> bool {
        self == b || self.is_smaller(b)
    }
}

/// The four scopes of a role assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scopes {
    pub recipient_read: ScopeType,
    pub recipient_write: ScopeType,
    pub config_read: ScopeType,
    pub config_write: ScopeType,
}

impl Scopes {
    pub const NOT_APPLICABLE: Scopes = Scopes {
        recipient_read: ScopeType::NotApplicable,
        recipient_write: ScopeType::NotApplicable,
        config_read: ScopeType::NotApplicable,
        config_write: ScopeType::NotApplicable,
    };
}

// ---- stored state

/// Who a role assignment is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssigneeRef {
    User(i64),
    /// A security group of the directory.
    SecurityGroup(i64),
    /// A role group, by name.
    RoleGroup(String),
    /// A role assignment policy, by name.
    Policy(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberRef {
    Account(i64),
    Group(i64),
}

impl MemberRef {
    pub fn of(m: Member) -> Option<MemberRef> {
        match m {
            Member::Account(a) => Some(MemberRef::Account(a)),
            Member::Group(g) => Some(MemberRef::Group(g)),
            Member::Contact(_) => None,
        }
    }
}

/// A role group the operator changed or created. A built-in role group without a record has no members and the default
/// description. The `ADGroup` of `RecipientTypeDetails.RoleGroup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRec {
    pub name: String,
    pub guid: String,
    pub description: Option<String>,
    pub display_name: Option<String>,
    pub managed_by: Vec<i64>,
    /// The Organization Management role group is also an owner (the default of `New-RoleGroup`: it adds the executing user to it).
    #[serde(default)]
    pub om_manages: bool,
    pub members: Vec<MemberRef>,
    pub created: i64,
    pub changed: i64,
}

/// An assignment of a role other than the impersonation ones kept in [`crate::rbac`]. Scopes follow the role unless the
/// recipient write scope is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignRec {
    pub name: String,
    pub role: String,
    pub assignee: AssigneeRef,
    pub delegation: Delegation,
    pub enabled: bool,
    /// `RecipientWriteScope` when it differs from the role's implicit one.
    pub recipient_write: Option<ScopeType>,
    pub custom_scope: Option<String>,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRec {
    pub name: String,
    pub guid: String,
    pub description: Option<String>,
    pub is_default: Option<bool>,
    pub created: i64,
    pub changed: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Role group records, by lower-case name.
    #[serde(default)]
    pub groups: BTreeMap<String, GroupRec>,
    /// Role groups removed (custom ones are simply dropped from `groups`; built-in ones cannot be removed).
    #[serde(default)]
    pub assignments: Vec<AssignRec>,
    /// Lower-case names of built-in assignments an operator removed.
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub policies: BTreeMap<String, PolicyRec>,
    /// The role assignment policy of a mailbox (account id to policy name); absent: the default policy.
    #[serde(default)]
    pub user_policy: BTreeMap<i64, String>,
}

pub async fn load_state(store: &Store) -> ex_store::Result<Loaded<State>> {
    Ok(Loaded::read(match store.dir_meta(STATE_KEY).await? {
        Some(json) => serde_json::from_str(&json).map_err(|e| ex_store::Error::Invalid(format!("{STATE_KEY}: {e}")))?,
        None => State::default(),
    }))
}

pub async fn save_state(store: &Store, st: &Loaded<State>) -> ex_store::Result<()> {
    const OBJECT: Shape = Shape::Record(&[]);
    const SHAPE: Shape = Shape::Record(&[
        ("groups", Shape::Map(&OBJECT)),
        ("assignments", Shape::Objects { id: "guid", name: Some("name"), item: &OBJECT }),
        ("policies", Shape::Map(&OBJECT)),
        ("user_policy", Shape::Map(&Shape::Value)),
    ]);
    let check = |current: Option<&State>, merged: &mut State| check_state(current, st, merged);
    store.save_dir_meta_checked(STATE_KEY, st, SHAPE, None, check).await.map(drop)
}

/// The limits of role groups, members, policies and assignments, and the single default policy, on what is about to be
/// stored (`mine` is what this writer holds).
fn check_state(current: Option<&State>, mine: &State, merged: &mut State) -> ex_store::Result<()> {
    let empty = State::default();
    let current = current.unwrap_or(&empty);
    crate::within(current.assignments.len(), merged.assignments.len(), MAX_ASSIGNMENTS, || "The maximum number of management role assignments already exists.".into())?;
    let groups = |s: &State| Rbac { state: Loaded::read(s.clone()), legacy: Vec::new() }.role_groups().len();
    crate::within(groups(current), groups(merged), MAX_GROUPS, || "The maximum number of management role groups already exists.".into())?;
    for (name, g) in &merged.groups {
        let before = current.groups.get(name).map_or(0, |g| g.members.len());
        crate::within(before, g.members.len(), MAX_MEMBERS, || "The role group has the maximum number of members.".into())?;
    }
    crate::within(current.policies.len(), merged.policies.len(), MAX_GROUPS - 1, || "The maximum number of role assignment policies already exists.".into())?;
    let is_default = |s: &State, k: &str| s.policies.get(k).is_some_and(|p| p.is_default == Some(true));
    // Made the default by another administrator after this one read it.
    if let Some((_, gone)) = current.policies.iter().find(|(k, p)| p.is_default == Some(true) && !merged.policies.contains_key(*k)) {
        return Err(ex_store::Error::Refused(crate::retention::default_stays(&gone.name)));
    }
    if let Some(mine) = mine.policies.keys().find(|k| is_default(mine, k)).filter(|k| is_default(merged, k)).cloned() {
        for (k, p) in &mut merged.policies {
            if *k != mine && p.is_default == Some(true) {
                p.is_default = Some(false);
            }
        }
    }
    Ok(())
}

/// A stable GUID for an object derived from its name (the built-in objects have none in the tables).
pub fn name_guid(kind: &str, name: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    (kind, name.to_ascii_lowercase()).hash(&mut h1);
    let a = h1.finish();
    let mut h2 = std::collections::hash_map::DefaultHasher::new();
    (a, kind, "exmail").hash(&mut h2);
    let b = h2.finish();
    let mut x = [0u8; 16];
    x[..8].copy_from_slice(&a.to_be_bytes());
    x[8..].copy_from_slice(&b.to_be_bytes());
    x[6] = (x[6] & 0x0f) | 0x40;
    x[8] = (x[8] & 0x3f) | 0x80;
    let h: String = x.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

// ---- the whole picture

/// One role assignment as the cmdlets and the evaluator see it, wherever it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub name: String,
    pub role: &'static RoleDef,
    pub assignee: AssigneeRef,
    pub delegation: Delegation,
    pub enabled: bool,
    pub scopes: Scopes,
    pub custom_scope: Option<String>,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
    pub origin: Origin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Computed from the tables (`InstallCannedRbacRoleAssignments`, `...RAP`).
    BuiltIn,
    /// The key of [`crate::rbac`] (`ApplicationImpersonation` of users and security groups).
    Legacy,
    /// [`State::assignments`].
    Stored,
}

/// A role group as shown: the table (or the custom record) plus what the operator changed.
#[derive(Debug, Clone)]
pub struct RoleGroupView {
    pub name: String,
    pub description: String,
    pub display_name: Option<String>,
    pub guid: String,
    pub managed_by: Vec<i64>,
    /// Organization Management owns the group: no owner listed (built-in default) or [`GroupRec::om_manages`].
    pub om_manages: bool,
    pub members: Vec<MemberRef>,
    pub built_in: bool,
    pub created: i64,
    pub changed: i64,
}

/// A role assignment policy as shown.
#[derive(Debug, Clone)]
pub struct PolicyView {
    pub name: String,
    pub description: String,
    pub is_default: bool,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

/// Everything the cmdlets and the evaluator need, loaded once.
#[derive(Debug, Clone)]
pub struct Rbac {
    pub state: Loaded<State>,
    pub legacy: Vec<RoleAssignment>,
}

impl Rbac {
    pub async fn load(store: &Store) -> ex_store::Result<Rbac> {
        Ok(Rbac {
            state: load_state(store).await?,
            legacy: rbac::load_assignments(store).await?,
        })
    }

    // ---- role groups

    pub fn role_groups(&self) -> Vec<RoleGroupView> {
        let mut out: Vec<RoleGroupView> = ROLE_GROUPS
            .iter()
            .map(|d| {
                let rec = self.state.groups.get(&d.name.to_ascii_lowercase());
                RoleGroupView {
                    name: d.name.to_owned(),
                    description: rec.and_then(|r| r.description.clone()).unwrap_or_else(|| d.description.to_owned()),
                    display_name: rec.and_then(|r| r.display_name.clone()),
                    guid: rec.map(|r| r.guid.clone()).unwrap_or_else(|| name_guid("rolegroup", d.name)),
                    managed_by: rec.map(|r| r.managed_by.clone()).unwrap_or_default(),
                    om_manages: rec.is_none_or(|r| r.managed_by.is_empty() || r.om_manages),
                    members: rec.map(|r| r.members.clone()).unwrap_or_default(),
                    built_in: true,
                    created: rec.map_or(0, |r| r.created),
                    changed: rec.map_or(0, |r| r.changed),
                }
            })
            .collect();
        for rec in self.state.groups.values() {
            if ROLE_GROUPS.iter().any(|d| d.name.eq_ignore_ascii_case(&rec.name)) {
                continue;
            }
            out.push(RoleGroupView {
                name: rec.name.clone(),
                description: rec.description.clone().unwrap_or_default(),
                display_name: rec.display_name.clone(),
                guid: rec.guid.clone(),
                managed_by: rec.managed_by.clone(),
                om_manages: rec.managed_by.is_empty() || rec.om_manages,
                members: rec.members.clone(),
                built_in: false,
                created: rec.created,
                changed: rec.changed,
            });
        }
        out
    }

    pub fn role_group(&self, name: &str) -> Option<RoleGroupView> {
        self.role_groups().into_iter().find(|g| g.name.eq_ignore_ascii_case(name.trim()))
    }

    // ---- policies

    pub fn policies(&self) -> Vec<PolicyView> {
        let default_rec = self.state.policies.get(&DEFAULT_POLICY.to_ascii_lowercase());
        let mut out = vec![PolicyView {
            name: DEFAULT_POLICY.to_owned(),
            description: default_rec.and_then(|r| r.description.clone()).unwrap_or_else(|| DEFAULT_POLICY_DESCRIPTION.to_owned()),
            is_default: true,
            guid: default_rec.map(|r| r.guid.clone()).unwrap_or_else(|| name_guid("policy", DEFAULT_POLICY)),
            created: default_rec.map_or(0, |r| r.created),
            changed: default_rec.map_or(0, |r| r.changed),
        }];
        for rec in self.state.policies.values() {
            if rec.name.eq_ignore_ascii_case(DEFAULT_POLICY) {
                continue;
            }
            out.push(PolicyView {
                name: rec.name.clone(),
                description: rec.description.clone().unwrap_or_default(),
                is_default: false,
                guid: rec.guid.clone(),
                created: rec.created,
                changed: rec.changed,
            });
        }
        // `Set-RoleAssignmentPolicy -IsDefault` moves the default flag.
        if let Some(d) = self.state.policies.values().find(|r| r.is_default == Some(true) && !r.name.eq_ignore_ascii_case(DEFAULT_POLICY)) {
            for p in &mut out {
                p.is_default = p.name.eq_ignore_ascii_case(&d.name);
            }
        }
        out
    }

    /// The policy of a mailbox: its own, else the default one.
    pub fn policy_of(&self, account: i64) -> Option<String> {
        if let Some(p) = self.state.user_policy.get(&account) {
            return Some(p.clone());
        }
        self.policies().into_iter().find(|p| p.is_default).map(|p| p.name)
    }

    // ---- assignments

    fn built_in_assignments(&self) -> Vec<Assignment> {
        let mut out = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let removed = |name: &str| self.state.removed.iter().any(|r| r.eq_ignore_ascii_case(name));
        for g in ROLE_GROUPS {
            for (rt, dl) in g.roles {
                let Some(role) = root_role_of_type(rt) else { continue };
                if NOT_INSTALLED.contains(rt) {
                    continue;
                }
                let delegation = parse_delegation(dl);
                let name = rbac::unique_assignment_name(role.name, g.name, delegation, &|n| seen.iter().any(|x: &String| x.eq_ignore_ascii_case(n)));
                seen.push(name.clone());
                if removed(&name) {
                    continue;
                }
                out.push(self.assignment(name, role, AssigneeRef::RoleGroup(g.name.to_owned()), delegation, true, None, None, Origin::BuiltIn));
            }
        }
        // Every end-user root role is also delegated
        // org-wide to Organization Management.
        if let Some(om) = ROLE_GROUPS.iter().map(|g| g.name).find(|n| *n == "Organization Management") {
            for role in ROLES.iter().filter(|r| r.is_root() && r.is_end_user()) {
                let listed = ROLE_GROUPS.iter().any(|g| g.name == om && g.roles.iter().any(|(t, d)| *t == role.role_type && *d == "DelegatingOrgWide"));
                if listed {
                    continue;
                }
                let name = rbac::unique_assignment_name(role.name, om, Delegation::DelegatingOrgWide, &|n| seen.iter().any(|x: &String| x.eq_ignore_ascii_case(n)));
                seen.push(name.clone());
                if removed(&name) {
                    continue;
                }
                out.push(self.assignment(name, role, AssigneeRef::RoleGroup(om.to_owned()), Delegation::DelegatingOrgWide, true, None, None, Origin::BuiltIn));
            }
        }
        for rt in RAP_ROLE_TYPES {
            let Some(role) = root_role_of_type(rt) else { continue };
            let name = rbac::unique_assignment_name(role.name, DEFAULT_POLICY, Delegation::Regular, &|n| seen.iter().any(|x: &String| x.eq_ignore_ascii_case(n)));
                seen.push(name.clone());
            if removed(&name) {
                continue;
            }
            out.push(self.assignment(name, role, AssigneeRef::Policy(DEFAULT_POLICY.to_owned()), Delegation::Regular, true, None, None, Origin::BuiltIn));
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn assignment(
        &self,
        name: String,
        role: &'static RoleDef,
        assignee: AssigneeRef,
        delegation: Delegation,
        enabled: bool,
        write: Option<ScopeType>,
        custom: Option<String>,
        origin: Origin,
    ) -> Assignment {
        let mut scopes = role.scopes();
        if let Some(w) = write {
            scopes.recipient_write = w;
        }
        Assignment {
            guid: name_guid("assignment", &name),
            name,
            role,
            assignee,
            delegation,
            enabled,
            scopes,
            custom_scope: custom,
            created: 0,
            changed: 0,
            origin,
        }
    }

    /// Every role assignment: built-in, the impersonation ones and the stored ones. Entries whose role is unknown (a table
    /// from another build) are left out: they grant nothing.
    pub fn assignments(&self) -> Vec<Assignment> {
        let mut out = self.built_in_assignments();
        if let Some(role) = role_by_name(rbac::ROLE_APPLICATION_IMPERSONATION) {
            for a in &self.legacy {
                let write = match a.scope {
                    WriteScope::Organization => ScopeType::Organization,
                    WriteScope::Self_ => ScopeType::Self_,
                    WriteScope::CustomRecipientScope => ScopeType::CustomRecipientScope,
                    WriteScope::ExclusiveRecipientScope => ScopeType::ExclusiveRecipientScope,
                };
                let assignee = match a.assignee {
                    Assignee::User(u) => AssigneeRef::User(u),
                    Assignee::Group(g) => AssigneeRef::SecurityGroup(g),
                };
                let mut x = self.assignment(a.name.clone(), role, assignee, a.delegation, a.enabled, Some(write), a.custom_scope.clone(), Origin::Legacy);
                x.guid = a.guid.clone();
                x.created = a.created;
                x.changed = a.changed;
                out.push(x);
            }
        }
        for a in &self.state.assignments {
            let Some(role) = role_by_name(&a.role) else { continue };
            let mut x = self.assignment(a.name.clone(), role, a.assignee.clone(), a.delegation, a.enabled, a.recipient_write, a.custom_scope.clone(), Origin::Stored);
            x.guid = a.guid.clone();
            x.created = a.created;
            x.changed = a.changed;
            out.push(x);
        }
        out
    }

    pub fn assignment_by_name(&self, name: &str) -> Option<Assignment> {
        self.assignments().into_iter().find(|a| a.name.eq_ignore_ascii_case(name.trim()))
    }

    pub fn assignment_name_taken(&self, name: &str) -> bool {
        self.assignments().iter().any(|a| a.name.eq_ignore_ascii_case(name))
    }

    // ---- who is covered by what

    /// Is the account a member of the role group, directly, through nested security groups or through nested role groups?
    // The role group is a universal security group; the token of the user holds its nested memberships
    // (`ExchangeRunspaceConfiguration.GetNestedSecurityGroupMembership`).
    pub fn in_role_group(&self, snap: &Snapshot, account: i64, group: &str) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        self.in_role_group_inner(snap, account, group, &mut seen)
    }

    fn in_role_group_inner(&self, snap: &Snapshot, account: i64, group: &str, seen: &mut std::collections::BTreeSet<String>) -> bool {
        if !seen.insert(group.to_ascii_lowercase()) {
            return false;
        }
        let Some(g) = self.role_group(group) else { return false };
        for m in &g.members {
            match *m {
                MemberRef::Account(a) if a == account => return true,
                MemberRef::Group(id) if group_has_account(snap, id, account) => return true,
                _ => {}
            }
        }
        // A role group nested in a role group: its assignments flow to the members of the outer one only when the outer
        // group is a member of the inner (not modelled: Exchange requires the member to be a user or security group).
        false
    }

    /// Does the assignee cover the account?
    pub fn covers(&self, snap: &Snapshot, assignee: &AssigneeRef, account: i64) -> bool {
        match assignee {
            AssigneeRef::User(u) => *u == account && snap.account(account).is_some(),
            AssigneeRef::SecurityGroup(g) => group_has_account(snap, *g, account),
            AssigneeRef::RoleGroup(name) => self.in_role_group(snap, account, name),
            AssigneeRef::Policy(name) => snap.account(account).is_some() && self.policy_of(account).is_some_and(|p| p.eq_ignore_ascii_case(name)),
        }
    }
}

pub fn parse_delegation(s: &str) -> Delegation {
    match s {
        "Delegating" => Delegation::Delegating,
        "DelegatingOrgWide" => Delegation::DelegatingOrgWide,
        _ => Delegation::Regular,
    }
}

/// Is the account in the security group, through static members and nested security groups?
// The user's token holds the nested universal security groups; distribution and dynamic groups give nothing.
fn group_has_account(snap: &Snapshot, group: i64, account: i64) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![group];
    while let Some(g) = stack.pop() {
        if !seen.insert(g) {
            continue;
        }
        let Some(data) = snap.group(g) else { continue };
        if !data.security {
            continue;
        }
        for m in snap.direct_members(g) {
            match *m {
                Member::Account(a) if a == account => return true,
                Member::Group(n) => stack.push(n),
                _ => {}
            }
        }
    }
    false
}
