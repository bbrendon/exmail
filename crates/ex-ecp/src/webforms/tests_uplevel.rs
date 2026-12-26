//! The uplevel rendering against the lab: each page was captured twice in one go, without a `User-Agent` (`dn-*`) and with
//! Edge's (`ua-*`), in `analysis/raw/ecp-captures`. Whenever a golden test renders one of these pages, the lines that
//! change between exmail's two renderings must be exactly the lines that change between the lab's two, so the downlevel
//! golden test plus this one give the uplevel page. Normalised: line ends, `ecpCanary`, `__VIEWSTATE`, GUIDs and the form's
//! `vm-PreLoadResults` (data).

use super::browser::{Browser, EDGE};
use super::engine::Env;

const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";

/// (a mailbox user's page, the URL, the capture's name)
const PAGES: &[(bool, &str, &str)] = &[
    (false, "/ecp/Servers/Servers.slab?showhelp=false", "sv-p-servers.body"),
    (false, "/ecp/DBMgmt/Databases.aspx?showhelp=false", "sv-p-databases.body"),
    (false, "/ecp/DBMgmt/Databases.slab?showhelp=false", "sv-p-databases-slab.body"),
    (false, "/ecp/VDirMgmt/VirtualDirectories.aspx?showhelp=false", "sv-p-vdirs.body"),
    (false, "/ecp/VDirMgmt/VirtualDirectories.slab?showhelp=false", "sv-p-vdirs-slab.body"),
    (false, "/ecp/Servers/ViewServerDetails.aspx?showhelp=false&id=eb8282d2-f03a-4832-b836-485fe7016a0d", "sv-p-vsd.body"),
    (false, "/ecp/Servers/EditServer.aspx?showhelp=false&id=eb8282d2-f03a-4832-b836-485fe7016a0d", "sv-p-es.body"),
    (false, "/ecp/DBMgmt/ViewDatabaseDetails.aspx?showhelp=false&id=404978a9-0d8f-4adb-8b28-5312192037c0", "sv-p-vdd.body"),
    (false, "/ecp/DBMgmt/EditDatabase.aspx?showhelp=false&id=404978a9-0d8f-4adb-8b28-5312192037c0", "sv-p-ed.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=OWAVirtualDirectory&id=60a72ff9-2f69-408c-a12d-e80ddf9cf6b9", "sv-p-vd-view-OWA.body"),
    (false, "/ecp/VDirMgmt/EditOWAVDir.aspx?showhelp=false&id=60a72ff9-2f69-408c-a12d-e80ddf9cf6b9", "sv-p-vd-edit-OWA.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=ECPVirtualDirectory&id=6e724932-ef59-42df-afb9-70da13a98d23", "sv-p-vd-view-ECP.body"),
    (false, "/ecp/VDirMgmt/EditECPVDir.aspx?showhelp=false&id=6e724932-ef59-42df-afb9-70da13a98d23", "sv-p-vd-edit-ECP.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=EWSVirtualDirectory&id=ba09dd1d-38f5-45e5-af73-5b11e2ff7425", "sv-p-vd-view-EWS.body"),
    (false, "/ecp/VDirMgmt/EditEWSVDir.aspx?showhelp=false&id=ba09dd1d-38f5-45e5-af73-5b11e2ff7425", "sv-p-vd-edit-EWS.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=OABVirtualDirectory&id=113f5dca-0ea8-4093-81e2-da16bbb4f987", "sv-p-vd-view-OAB.body"),
    (false, "/ecp/VDirMgmt/EditOABVDir.aspx?showhelp=false&id=113f5dca-0ea8-4093-81e2-da16bbb4f987", "sv-p-vd-edit-OAB.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=MapiVirtualDirectory&id=e712643f-8ad4-4e64-a1b5-104d62d69556", "sv-p-vd-view-Mapi.body"),
    (false, "/ecp/VDirMgmt/EditMapiVDir.aspx?showhelp=false&id=e712643f-8ad4-4e64-a1b5-104d62d69556", "sv-p-vd-edit-Mapi.body"),
    (false, "/ecp/VDirMgmt/ViewVirtualDirectory.aspx?schema=EASVirtualDirectory&id=9ea45592-dd33-4210-90b4-ce8cedc56e34", "sv-p-vd-view-EAS.body"),
    (false, "/ecp/VDirMgmt/EditEASVDir.aspx?showhelp=false&id=9ea45592-dd33-4210-90b4-ce8cedc56e34", "sv-p-vd-edit-EAS.body"),
    (false, "/ecp/", "p-admin.body"),
    (false, "/ecp/UsersGroups/Mailboxes.slab", "p-slab.body"),
    (false, "/ecp/UsersGroups/DistributionGroups.slab", "p-slab-DistributionGroups.body"),
    (false, "/ecp/UsersGroups/Contacts.slab", "p-slab-Contacts.body"),
    (false, "/ecp/UsersGroups/ResourceMailboxes.slab", "p-slab-ResourceMailboxes.body"),
    (false, "/ecp/UsersGroups/SharedMailboxes.slab", "p-slab-SharedMailboxes.body"),
    (false, "/ecp/UsersGroups/NewMailboxOnPremises.aspx?pwmcid=1&exsvurl=1", "p-newmailbox.body"),
    (false, "/ecp/UsersGroups/EditMailbox.aspx?pwmcid=1&id=2f5a465b-6ac4-4c58-8761-7ffb246c3771&exsvurl=1", "p-editmailbox.body"),
    (false, "/ecp/UsersGroups/EditDistributionGroup.aspx?pwmcid=1&id=d5a3a16b-2df2-44b7-9567-85099534b335&exsvurl=1", "p-g8-EditDistributionGroup.body"),
    (false, "/ecp/UsersGroups/EditSecurityDistributionGroup.aspx?pwmcid=1&id=eb170a93-03c3-40ac-9cee-bdac94dd7bea&exsvurl=1", "p-g8-EditSecurityDistributionGroup.body"),
    (false, "/ecp/UsersGroups/EditContact.aspx?pwmcid=1&id=fe9b16e9-c1ae-47de-a315-cdc561280f76&exsvurl=1", "p-g8-EditContact.body"),
    (false, "/ecp/UsersGroups/EditMailUser.aspx?pwmcid=1&id=5ada2792-65fe-4802-b558-c204189b4bdb&exsvurl=1", "p-g8-EditMailUser.body"),
    (false, "/ecp/UsersGroups/EditRoomMailbox.aspx?pwmcid=1&id=fee7773a-4033-4c40-8bc9-664d03984013&exsvurl=1", "p-g8-EditRoomMailbox.body"),
    (false, "/ecp/UsersGroups/EditEquipmentMailbox.aspx?pwmcid=1&id=d1e64431-9f52-45df-bd30-e00e2cdee96d&exsvurl=1", "p-g8-EditEquipmentMailbox.body"),
    (false, "/ecp/UsersGroups/EditSharedMailbox.aspx?pwmcid=1&id=0138f797-e30c-47b9-bd76-19cb1edd15fa&exsvurl=1", "p-g8-EditSharedMailbox.body"),
    (false, "/ecp/UsersGroups/NewContact.aspx?pwmcid=1&exsvurl=1", "p-g8-NewContact.body"),
    (false, "/ecp/UsersGroups/NewDynamicDistributionGroup.aspx?pwmcid=1&exsvurl=1", "p-g8-NewDynamicDistributionGroup.body"),
    (false, "/ecp/UsersGroups/NewEquipmentMailbox.aspx?pwmcid=1&exsvurl=1", "p-g8-NewEquipmentMailbox.body"),
    (false, "/ecp/UsersGroups/NewMailUser.aspx?pwmcid=1&exsvurl=1", "p-g8-NewMailUser.body"),
    (false, "/ecp/UsersGroups/NewPlainDistributionGroup.aspx?pwmcid=1&exsvurl=1", "p-g8-NewPlainDistributionGroup.body"),
    (false, "/ecp/UsersGroups/NewRoomMailbox.aspx?pwmcid=1&exsvurl=1", "p-g8-NewRoomMailbox.body"),
    (false, "/ecp/UsersGroups/NewSecurityDistributionGroup.aspx?pwmcid=1&exsvurl=1", "p-g8-NewSecurityDistributionGroup.body"),
    (false, "/ecp/UsersGroups/NewSharedMailbox.aspx?pwmcid=1&exsvurl=1", "p-g8-NewSharedMailbox.body"),
    (false, "/ecp/UsersGroups/EditDynamicDistributionGroup.aspx?pwmcid=1&exsvurl=1", "p-g8-EditDynamicDistributionGroup.body"),
    (false, "/ecp/UsersGroups/ViewDistributionGroupDetails.aspx?pwmcid=1&exsvurl=1", "p-g8-ViewDistributionGroupDetails.body"),
    (false, "/ecp/UsersGroups/ViewDynamicDistributionGroupDetails.aspx?pwmcid=1&exsvurl=1", "p-g8-ViewDynamicDistributionGroupDetails.body"),
    (false, "/ecp/UsersGroups/ViewRecipientDetails.aspx?pwmcid=1&exsvurl=1", "p-g8-ViewRecipientDetails.body"),
    (false, "/ecp/UsersGroups/ViewRoomMailboxDetails.aspx?pwmcid=1&exsvurl=1", "p-g8-ViewRoomMailboxDetails.body"),
    (false, "/ecp/AcceptedDomain/AcceptedDomains.slab", "p-ad-slab.body"),
    (false, "/ecp/AcceptedDomain/AcceptedDomainsDetails.aspx?id=d7b79be0-0d06-422f-8b31-26e92a13325a", "p-ad-details.body"),
    (false, "/ecp/AcceptedDomain/EditAcceptedDomain.aspx?pwmcid=1&id=d7b79be0-0d06-422f-8b31-26e92a13325a&exsvurl=1", "p-ad-edit.body"),
    (false, "/ecp/AcceptedDomain/NewAcceptedDomain.aspx?pwmcid=1&exsvurl=1", "p-ad-new.body"),
    (false, "/ecp/MessageTrace/MessageTrace.slab", "p-mt-slab.body"),
    (false, "/ecp/RulesEditor/JournalRules.slab", "p-jr-slab.body"),
    (false, "/ecp/RulesEditor/NewJournalRule.aspx?pwmcid=1&exsvurl=1", "p-jr-new.body"),
    (false, "/ecp/RulesEditor/EditJournalRule.aspx?pwmcid=1&id=d4e7568f-4f43-4fc9-b9ed-13a99bb76fbe&exsvurl=1", "p-jr-edit.body"),
    (false, "/ecp/RulesEditor/EditJournalReportNdrAddress.aspx?pwmcid=1&exsvurl=1", "p-ndr-edit.body"),
    (false, "/ecp/RulesEditor/TransportRules.slab", "p-tr-slab.body"),
    (false, "/ecp/ConnectorMgmt/ReceiveConnectors.slab", "p-rc-slab.body"),
    (false, "/ecp/ConnectorMgmt/SendConnectors.slab", "p-sc-slab.body"),
    (false, "/ecp/ConnectorMgmt/NewReceiveConnector.aspx?pwmcid=1&exsvurl=1", "p-rc-new.body"),
    (false, "/ecp/ConnectorMgmt/NewSendConnector.aspx?pwmcid=1&exsvurl=1", "p-sc-new.body"),
    (false, "/ecp/ConnectorMgmt/EditReceiveConnector.aspx?pwmcid=1&id=1685a7ac-5512-4824-9587-9d530d81c061&exsvurl=1", "p-rc-edit-defaultfront.body"),
    (false, "/ecp/ConnectorMgmt/ViewReceiveConnectorDetails.aspx?id=1685a7ac-5512-4824-9587-9d530d81c061", "p-rc-view-defaultfront.body"),
    (false, "/ecp/ConnectorMgmt/IPAddressEntry.aspx?new=true&title=PWTRAS&caption=NIAE&pwmcid=1&exsvurl=1", "p-ip-new.body"),
    (false, "/ecp/ConnectorMgmt/IPAddressEntry.aspx?new=false&title=PWTRAS&caption=EIAE&pwmcid=1&exsvurl=1", "p-ip-edit.body"),
    (false, "/ecp/ConnectorMgmt/IPBindingEntry.aspx?new=true&title=PWTNAB&caption=NIAE&pwmcid=1&exsvurl=1", "p-ipb-new.body"),
    (false, "/ecp/ConnectorMgmt/IPBindingEntry.aspx?new=false&title=PWTNAB&caption=EIAE&pwmcid=1&exsvurl=1", "p-ipb-edit.body"),
    (false, "/ecp/ConnectorMgmt/AddressSpaceEntry.aspx?new=true&pwmcid=1&exsvurl=1", "p-as-new.body"),
    (false, "/ecp/ConnectorMgmt/DomainEntry.aspx?new=true&pwmcid=1&exsvurl=1", "p-dom-new.body"),
    (false, "/ecp/ConnectorMgmt/EditSendConnector.aspx?pwmcid=1&id=86b8c4c6-a668-417a-9110-2c7c58761f88&exsvurl=1", "p-sc-edit-zz.body"),
    (false, "/ecp/ConnectorMgmt/ViewSendConnectorDetails.aspx?id=86b8c4c6-a668-417a-9110-2c7c58761f88", "p-sc-view-zz.body"),
    (false, "/ecp/ConnectorMgmt/ReceiveConnectors.aspx", "sh-ReceiveConnectors.aspx.true.body"),
    (false, "/ecp/ConnectorMgmt/ReceiveConnectors.aspx?showhelp=false", "sh-ReceiveConnectors.aspx.false.body"),
    (false, "/ecp/ConnectorMgmt/SendConnectors.aspx", "sh-SendConnectors.aspx.true.body"),
    (false, "/ecp/ConnectorMgmt/SendConnectors.aspx?showhelp=false", "sh-SendConnectors.aspx.false.body"),
    (false, "/ecp/PublicFolders/PublicFoldersMailboxes.aspx", "sh-PublicFoldersMailboxes.aspx.true.body"),
    (false, "/ecp/PublicFolders/PublicFoldersMailboxes.aspx?showhelp=false", "sh-PublicFoldersMailboxes.aspx.false.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&exsvurl=1", "p-tr-new.body"),
    (false, "/ecp/RulesEditor/EditTransportRule.aspx?pwmcid=1&id=10c23eb8-b141-4abd-af8f-c1b6ce09fa81&exsvurl=1", "p-tr-edit.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&mode=copy&id=10c23eb8-b141-4abd-af8f-c1b6ce09fa81&exsvurl=1", "p-tr-copy.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=3&exsvurl=1", "p-tr-new-c3.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=4&exsvurl=1", "p-tr-new-c4.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=6&exsvurl=1", "p-tr-new-c6.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=7&exsvurl=1", "p-tr-new-c7.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=8&exsvurl=1", "p-tr-new-c8.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=9&exsvurl=1", "p-tr-new-c9.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=10&exsvurl=1", "p-tr-new-c10.body"),
    (false, "/ecp/RulesEditor/NewTransportRule.aspx?pwmcid=1&configId=11&exsvurl=1", "p-tr-new-c11.body"),
    (false, "/ecp/PhoneVoice/ActiveSyncAccess.aspx", "m-ActiveSyncAccess.body"),
    (false, "/ecp/PhoneVoice/MobileDevicePolicies.slab", "m-MobileDevicePolicies-slab.body"),
    (false, "/ecp/PhoneVoice/ActiveSyncSettings.slab", "m-ActiveSyncSettings-slab.body"),
    (false, "/ecp/PhoneVoice/QuarantinedDevices.slab", "m-QuarantinedDevices-slab.body"),
    (false, "/ecp/PhoneVoice/DeviceAccessRules.slab", "m-DeviceAccessRules-slab.body"),
    (false, "/ecp/PhoneVoice/NewMobileDeviceMailboxPolicy.aspx", "m-NewMobileDeviceMailboxPolicy-aspx.body"),
    (false, "/ecp/PhoneVoice/EditMobileDeviceMailboxPolicy.aspx?id=dc495226-006e-4e0d-ad58-73c874920042", "m-EditMobileDeviceMailboxPolicy-aspx-id.body"),
    (false, "/ecp/PhoneVoice/ViewMobileDevicePolicyDetails.aspx?id=dc495226-006e-4e0d-ad58-73c874920042", "m-ViewMobileDevicePolicyDetails-aspx-id.body"),
    (false, "/ecp/PhoneVoice/EditActiveSyncSettings.aspx", "m-EditActiveSyncSettings-aspx.body"),
    (false, "/ecp/PhoneVoice/NewDeviceAccessRule.aspx", "m-NewDeviceAccessRule-aspx.body"),
    (false, "/ecp/PhoneVoice/EditDeviceAccessRule.aspx?id=x", "m-EditDeviceAccessRule-aspx-id.body"),
    (false, "/ecp/PhoneVoice/ActiveSyncAccess.aspx?showhelp=false", "sh-ActiveSyncAccess.aspx.false.body"),
    (false, "/ecp/VDirMgmt/BulkEditAutodiscoverVDir.aspx?showhelp=false", "w-BulkAutodiscover.body"),
    (false, "/ecp/VDirMgmt/BulkEditEASVDir.aspx?showhelp=false", "w-BulkEAS.body"),
    (false, "/ecp/VDirMgmt/BulkEditECPVDir.aspx?showhelp=false", "w-BulkECP.body"),
    (false, "/ecp/VDirMgmt/BulkEditEWSVDir.aspx?showhelp=false", "w-BulkEWS.body"),
    (false, "/ecp/VDirMgmt/BulkEditMapiVDir.aspx?showhelp=false", "w-BulkMapi.body"),
    (false, "/ecp/VDirMgmt/BulkEditOABVDir.aspx?showhelp=false", "w-BulkOAB.body"),
    (false, "/ecp/VDirMgmt/BulkEditOwaVDir.aspx?showhelp=false", "w-BulkOwa.body"),
    (false, "/ecp/VDirMgmt/BulkEditPowershellVDir.aspx?showhelp=false", "w-BulkPowershell.body"),
    (false, "/ecp/VDirMgmt/BulkEditExternalUrl.aspx?showhelp=false", "w-BulkExtUrl.body"),
    (false, "/ecp/VDirMgmt/BulkEditMixedVDir.aspx?showhelp=false", "w-BulkMixedV.body"),
    (false, "/ecp/BulkEdit/bulkeditmixed.aspx?showhelp=false", "w-bulkeditmixed.body"),
    (false, "/ecp/BulkEdit/bulkeditmailbox.aspx?showhelp=false", "w-bulkeditmailbox.body"),
    (false, "/ecp/UsersGroups/DistributionGroups.aspx", "w-DistributionGroups.body"),
    (false, "/ecp/UsersGroups/AddEmaiLAddress.aspx?showhelp=false", "w-AddEmail.body"),
    (false, "/ecp/UsersGroups/ViewUserMailboxDetails.aspx?id=2f5a465b-6ac4-4c58-8761-7ffb246c3771", "w-ViewUserMbx.body"),
    (false, "/ecp/UsersGroups/AdminRoleGroups.slab?exsvurl=1", "p9-pg-rg-slab.body"),
    (false, "/ecp/UsersGroups/RoleAssignmentPolicies.slab?exsvurl=1", "p9-pg-pol-slab.body"),
    (false, "/ecp/Pickers/AcceptedDomainPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_AcceptedDomainPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/AddressListPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_AddressListPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/AdminPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_AdminPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/AdUserPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_AdUserPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/AllowedSenderPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_AllowedSenderPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ApplyToPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ApplyToPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ArbitrationMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ArbitrationMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/BypassModerationPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_BypassModerationPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/CustomDateRangePicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_CustomDateRangePicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/CustomizedADUserPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_CustomizedADUserPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/DeliveryReportPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_DeliveryReportPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/DeviceTypePicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_DeviceTypePicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/DiscoveryMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_DiscoveryMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ExtendedMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ExtendedMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/FullAccessPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_FullAccessPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/GroupPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_GroupPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/GroupsDelegationPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_GroupsDelegationPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/JournalRecipientPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_JournalRecipientPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/JournalReportNdrPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_JournalReportNdrPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailboxDatabasePicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MailboxDatabasePicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailboxServerPickerForManageDAGMember.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MailboxServerPickerForManageDAGMember.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailUserAndMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MailUserAndMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailUserPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MailUserPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ManagementRolePicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ManagementRolePicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ManagerPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ManagerPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MemberPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MemberPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/MobileMailboxPolicyPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_MobileMailboxPolicyPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ModeratorPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ModeratorPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/OfflineAddressBookPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_OfflineAddressBookPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/OwnerPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_OwnerPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/PublicFolderPermissionPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_PublicFolderPermissionPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/RecipientPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_RecipientPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ResourceDelegatesPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ResourceDelegatesPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/RetentionPolicyTagPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_RetentionPolicyTagPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/RoleGroupPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_RoleGroupPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SearchMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SearchMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SecurityGroupPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SecurityGroupPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SecurityPrincipalPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SecurityPrincipalPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SendAsPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SendAsPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SendOnBehalfOfPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SendOnBehalfOfPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SharedMailboxMemberPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SharedMailboxMemberPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SourceMailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SourceMailboxPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/SourcePublicFolderPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_SourcePublicFolderPicker.aspx-multiple.body"),
    (false, "/ecp/Pickers/ThrottledUserPicker.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-Pickers_ThrottledUserPicker.aspx-multiple.body"),
    (false, "/ecp/UsersGroups/AddProxyEmailAddress.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-UsersGroups_AddProxyEmailAddress.aspx-multiple.body"),
    (false, "/ecp/UsersGroups/EditProxyEmailAddress.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-UsersGroups_EditProxyEmailAddress.aspx-multiple.body"),
    (false, "/ecp/RulesEditor/ADAttribute.aspx?pwmcid=1&exsvurl=1&mode=multiple", "pk-RulesEditor_ADAttribute.aspx-multiple.body"),
    (false, "/ecp/Pickers/MailboxPicker.aspx?pwmcid=1&exsvurl=1&mode=single", "pk2-mb-single.body"),
    (false, "/ecp/Pickers/MailboxPicker.aspx?mode=single&allowtyping=t", "pk2-mb-typing.body"),
    (false, "/ecp/Pickers/MailboxPicker.aspx?mode=multiple&allowtyping=t", "pk2-mb-typing-multi.body"),
    (false, "/ecp/Pickers/MemberPicker.aspx?mode=multiple&groupPicker=g", "pk2-mem-g.body"),
    (false, "/ecp/Pickers/MemberPicker.aspx?mode=single", "pk2-mem-single.body"),
    (false, "/ecp/Pickers/MailboxPicker.aspx?mode=multiple&showhelp=false", "pk2-mb-showhelp.body"),
    (false, "/ecp/Pickers/SecurityGroupPicker.aspx?mode=multiple&filter=abc", "pk2-secgrp-filter.body"),
    (false, "/ecp/Pickers/MailboxDatabasePicker.aspx?mode=single", "pk2-mdb-single.body"),
    (true, "/ecp/?rfr=owa", "o-start.body"),
    (true, "/ecp/Security/BlockOrAllow.aspx", "o-blockorallow.body"),
    (true, "/ecp/Organize/AutomaticReplies.slab", "o2-Organize_AutomaticReplies.slab.body"),
    (true, "/ecp/TroubleShooting/MobileDevices.slab", "o2-TroubleShooting_MobileDevices.slab.body"),
    (true, "/ecp/RulesEditor/InboxRules.slab", "o2-RulesEditor_InboxRules.slab.body"),
    (true, "/ecp/Customize/Messaging.aspx", "o3-Customize_Messaging.aspx.body"),
    (true, "/ecp/PersonalSettings/ViewAccount.slab", "o3-PersonalSettings_ViewAccount.slab.body"),
    (true, "/ecp/Customize/Calendar.aspx", "o3-calendar.aspx.body"),
    (true, "/ecp/Customize/Regional.aspx", "o3-Customize_Regional.aspx.body"),
    (true, "/ecp/RulesEditor/NewInboxRule.aspx?rfr=owa&exsvurl=1", "r12d-NewInboxRule.aspx.body"),
    (true, "/ecp/PersonalSettings/Password.aspx?showhelp=false", "ec-Password-user.body"),
    (true, "/ecp/Security/BlockOrAllow.aspx?showhelp=false&rfr=owa", "sh-BlockOrAllow.aspx.false.body"),
    (true, "/ecp/Customize/Messaging.aspx?showhelp=false&rfr=owa", "sh-Messaging.aspx.false.body"),
    (true, "/ecp/Organize/AutomaticReplies.slab?showhelp=false&rfr=owa", "sh-AutomaticReplies.slab.false.body"),
    (true, "/ecp/Customize/Regional.aspx?showhelp=false&rfr=owa", "sh-Regional.aspx.false.body"),
];

fn guids(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        let guid = b.get(i..i + 36).is_some_and(|g| g.iter().enumerate().all(|(n, c)| if matches!(n, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() }));
        if guid {
            o.push('G');
            i += 36;
        } else {
            let ch = s[i..].chars().next().unwrap_or_default();
            o.push(ch);
            i += ch.len_utf8();
        }
    }
    o
}

fn without_value(line: &str, attr: &str) -> String {
    match line.split_once(attr) {
        Some((a, rest)) => format!("{a}{attr}{}", rest.find('"').map_or("", |j| &rest[j..])),
        None => line.to_owned(),
    }
}

/// The text of a string value `"<key>":"..."`, or the items of `"<key>":[...]`, replaced by `_`.
fn blank(mut s: String, key: &str) -> String {
    let close = if key.ends_with('[') { ']' } else { '"' };
    let mut from = 0;
    while let Some(i) = s[from..].find(key).map(|i| from + i + key.len()) {
        let Some(j) = s[i..].find(close).map(|j| i + j) else { break };
        s.replace_range(i..j, "_");
        from = i;
    }
    s
}

/// The page without what legitimately differs from one request to the next (the other golden tests' normalisations): the
/// canary, the preloaded DDI answers (`edit_norm`), the time of the request (`Today`), the hash of the user name and the
/// phrases the server's roles decide (`NonWritablePhraseNames`).
fn lines(s: &str) -> Vec<String> {
    let mut s = super::tests::edit_norm(&s.replace('\r', ""));
    for key in ["\"Today\":\"", "\"UserIDHash\":\"", "\"NonWritablePhraseNames\":["] {
        s = blank(s, key);
    }
    s
        .split('\n')
        .map(|l| {
            let mut l = guids(l);
            // the form's action carries the request's query, which a test may give in another form than the capture was taken with
            for a in ["id=\"ecpCanary\" value=\"", "id=\"__VIEWSTATE\" value=\"", " action=\""] {
                l = without_value(&l, a);
            }
            // the data of the pane, which the test's host does not always answer
            if let Some((a, rest)) = l.split_once(" vm-PreLoadResults=\"") {
                l = format!("{a}{}", rest.split_once('"').map_or("", |(_, b)| b));
            }
            l
        })
        .collect()
}

/// The lines only in `a` and only in `b` (longest common subsequence).
pub(super) fn delta(a: &str, b: &str) -> (Vec<String>, Vec<String>) {
    let (mut a, mut b) = (lines(a), lines(b));
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    a.drain(..head);
    b.drain(..head);
    let tail = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    a.truncate(a.len() - tail);
    b.truncate(b.len() - tail);
    let (n, m) = (a.len(), b.len());
    let mut t = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * (m + 1) + j] = if a[i] == b[j] { t[(i + 1) * (m + 1) + j + 1] + 1 } else { t[(i + 1) * (m + 1) + j].max(t[i * (m + 1) + j + 1]) };
        }
    }
    let (mut i, mut j, mut gone, mut new) = (0, 0, Vec::new(), Vec::new());
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            (i, j) = (i + 1, j + 1);
        } else if j >= m || (i < n && t[(i + 1) * (m + 1) + j] >= t[i * (m + 1) + j + 1]) {
            gone.push(std::mem::take(&mut a[i]));
            i += 1;
        } else {
            new.push(std::mem::take(&mut b[j]));
            j += 1;
        }
    }
    (gone, new)
}

/// The browsers, besides Edge, whose captures (`<prefix>-<name>`) the pages of `AGENT_PAGES` are compared with.
const AGENTS: &[(&str, &str)] = &[
    ("ff", "Mozilla/5.0 (X11; Linux x86_64; rv:143.0) Gecko/20100101 Firefox/143.0"),
    ("sf", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"),
    ("ie", "Mozilla/5.0 (Windows NT 10.0; Trident/7.0; rv:11.0) like Gecko"),
];

/// The captures to compare `env`'s page with: those of its address, else those of its path (a test may render a page with
/// another query or object than it was captured with).
fn captures(env: &Env) -> Vec<&'static str> {
    let url = if env.query.is_empty() { env.path.to_owned() } else { format!("{}?{}", env.path, env.query) };
    let user = env.user_name != "svc-rea";
    let path = |u: &str| u.split('?').next().unwrap_or(u).to_owned();
    let exact: Vec<&str> = PAGES.iter().filter(|p| p.0 == user && p.1 == url).map(|p| p.2).collect();
    // `showhelp=false` is another page, not another object
    let hidden = |u: &str| u.contains("showhelp=false");
    if exact.is_empty() { PAGES.iter().filter(|p| p.0 == user && path(p.1) == env.path && hidden(p.1) == hidden(&url)).map(|p| p.2).collect() } else { exact }
}

/// The transport rule pages compare with the lab's formlets reduced to the ones exmail offers, as their downlevel tests do.
fn reduced(cap: &str, s: String) -> String {
    if ["p-tr-new", "p-tr-edit"].iter().any(|p| cap.starts_with(p)) { super::tests_tr::reduce(&s) } else { s }
}

/// What was compared, for `uplevel_coverage`.
fn record(kind: &str, cap: &str) {
    if let Ok(file) = std::env::var("UP_RECORD") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).expect("record file");
        f.write_all(format!("{kind}\t{cap}\n").as_bytes()).expect("record");
    }
}

/// `aria-hidden` of `EncodingLabel.OnInit` (Internet Explorer) is written on the error pages only (analysis/119).
fn page_lines(s: &str, ie: bool) -> Vec<String> {
    let l = lines(s);
    if ie { l.into_iter().map(|l| l.replace(" aria-hidden=\"false\"", "")).collect() } else { l }
}

fn first_difference(got: &[String], want: &[String]) -> String {
    let n = got.iter().zip(want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
    format!("line {}:\n exmail: {}\n lab:    {}", n + 1, got.get(n).map_or("<end>", String::as_str), want.get(n).map_or("<end>", String::as_str))
}

/// Called by `render_page` of the tests with the downlevel page of `env`. Where that page is the lab's (normalised) line
/// for line, the page for each browser must be the lab's line for line too. Elsewhere (a test's other data, or a page that
/// already differs downlevel) the changed lines are compared and only recorded: `uplevel_coverage` requires every captured
/// page to have been compared whole, or to be in one of its lists.
pub(super) fn check(env: &Env, down: &str) {
    for cap in captures(env) {
        // the lab mailbox the user pages were captured with is `ZZecpuplevel`
        let read = |prefix: &str| std::fs::read_to_string(format!("{CAPS}/{prefix}-{cap}")).ok().map(|s| reduced(cap, s.replace("ZZecpuplevel", env.user_name)));
        // `uplevel_coverage` fails on a missing capture
        let (Some(lab_down), Some(lab_up)) = (read("dn"), read("ua")) else { continue };
        // a capture of an error answer has no page to compare
        if !lab_down.contains("<form ") {
            continue;
        }
        let render = |ua: &str| super::shell::render_page_for(env, Browser::from_user_agent(ua)).unwrap_or_else(|e| panic!("{cap} for {ua}: {}", e.0)).html;
        let up = render(EDGE);
        if lines(down) == lines(&lab_down) {
            let (got, want) = (lines(&up), lines(&lab_up));
            assert!(got == want, "uplevel rendering of {cap}: {}", first_difference(&got, &want));
            record("whole", cap);
        } else {
            record(if delta(&lab_down, &lab_up) == delta(down, &up) { "lines" } else { "miss" }, cap);
        }
        for (prefix, ua) in AGENTS {
            let Some(lab) = read(prefix) else { continue };
            let ie = *prefix == "ie";
            if page_lines(down, ie) == page_lines(&lab_down, ie) {
                let (got, want) = (page_lines(&render(ua), ie), page_lines(&lab, ie));
                assert!(got == want, "{prefix} rendering of {cap}: {}", first_difference(&got, &want));
                record(prefix, cap);
            }
        }
    }
}

/// Captured pages whose downlevel page in the tests is not the lab's line for line (the tests' roles, objects, culture list and
/// preloaded data; each page's own test compares what is ported), so only the lines that change with the browser are compared.
const LINES_ONLY: &[&str] = &[
    "p-admin.body",
    "p-slab.body",
    "p-slab-SharedMailboxes.body",
    "p-jr-edit.body",
    "p-tr-edit.body",
    "w-ViewUserMbx.body",
    "o-start.body",
    "o2-Organize_AutomaticReplies.slab.body",
    "o3-PersonalSettings_ViewAccount.slab.body",
    "o3-Customize_Regional.aspx.body",
    "sh-BlockOrAllow.aspx.false.body",
    "sh-AutomaticReplies.slab.false.body",
    "sh-Regional.aspx.false.body",
];

/// Captured pages nothing is compared for.
const NOT_COMPARED: &[&str] = &[
    // the lab answers an error (nothing to port)
    "p-g8-ViewRoomMailboxDetails.body",
    "p-tr-copy.body",
    // exmail refuses the picker, or has no golden test rendering it (AddressListPicker)
    "pk-Pickers_AddressListPicker.aspx-multiple.body",
    "pk-Pickers_CustomDateRangePicker.aspx-multiple.body",
    "pk-Pickers_MailboxServerPickerForManageDAGMember.aspx-multiple.body",
    "pk-RulesEditor_ADAttribute.aspx-multiple.body",
    // exmail's downlevel page differs in its scripts (`wizard.js`)
    "o3-calendar.aspx.body",
];

/// Pages with a control that branches on the browser (text area keys, ellipsis label, details table, buttons, the picker's
/// browse button, the date picker), also captured with Firefox, Safari and Internet Explorer 11.
const AGENT_PAGES: &[&str] =
    &["p-g8-EditContact.body", "p-g8-EditRoomMailbox.body", "m-ActiveSyncAccess.body", "p-newmailbox.body", "p-tr-new-c9.body", "w-DistributionGroups.body"];

/// Runs the other page tests (in one process of their own) and requires every captured page to have been compared: whole,
/// or as `LINES_ONLY` says. Missing captures skip the test only as a whole.
#[test]
fn uplevel_coverage() {
    let exists = |name: String| std::path::Path::new(CAPS).join(name).exists();
    if !exists(format!("dn-{}", PAGES[0].2)) {
        eprintln!("skipped: no lab captures");
        return;
    }
    for (_, _, cap) in PAGES {
        assert!(exists(format!("dn-{cap}")) && exists(format!("ua-{cap}")), "captures of {cap} are missing");
    }
    for cap in AGENT_PAGES {
        assert!(AGENTS.iter().all(|a| exists(format!("{}-{cap}", a.0))), "browser captures of {cap} are missing");
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("record");
    let out = std::process::Command::new(std::env::current_exe().expect("test binary")).args(["webforms::", "--skip", "uplevel_coverage"]).env("UP_RECORD", &file).output().expect("run the page tests");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let record = std::fs::read_to_string(&file).unwrap_or_default();
    let has = |kind: &str, cap: &str| record.lines().any(|l| l.split_once('\t') == Some((kind, cap)));
    let mut wrong = Vec::new();
    let mut whole = 0;
    for (_, _, cap) in PAGES {
        let got = if has("whole", cap) {
            whole += 1;
            "whole"
        } else if has("lines", cap) {
            "lines"
        } else {
            "nothing"
        };
        let listed = if LINES_ONLY.contains(cap) { "lines" } else if NOT_COMPARED.contains(cap) { "nothing" } else { "whole" };
        if got != listed {
            wrong.push(format!("{cap}: compared {got}, expected {listed}"));
        }
    }
    for cap in AGENT_PAGES {
        wrong.extend(AGENTS.iter().filter(|a| !has(a.0, cap)).map(|a| format!("{cap}: not compared with {}", a.0)));
    }
    eprintln!("{whole} of {} captured pages compared whole", PAGES.len());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
