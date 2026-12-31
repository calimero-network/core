from enum import Enum


class ConsentResultKind(str, Enum):
    ACCEPTINVITE = "acceptInvite"
    ADDAPPS = "addApps"
    CREATEINVITE = "createInvite"
    CREATEORG = "createOrg"
    CREATEPUBLICLINK = "createPublicLink"
    DELEGATE = "delegate"
    DELETEORG = "deleteOrg"
    INSTALL = "install"
    LEAVEORG = "leaveOrg"
    OUTBOUND = "outbound"
    RELEASE = "release"
    REMOVEMEMBER = "removeMember"
    REMOVEMEMBERTEAMS = "removeMemberTeams"
    RENAMEORG = "renameOrg"
    REVOKEINVITE = "revokeInvite"
    REVOKEPUBLICLINK = "revokePublicLink"
    SETALLAPPS = "setAllApps"
    SETBYTESEGRESS = "setBytesEgress"
    SETCAPABILITIES = "setCapabilities"
    SETEGRESS = "setEgress"
    SETMEMBERROLE = "setMemberRole"
    SETMEMBERTEAMS = "setMemberTeams"
    UPDATEPOLICY = "updatePolicy"
    UPDATES = "updates"
    UPGRADE = "upgrade"
    UPGRADEUNIT = "upgradeUnit"

    def __str__(self) -> str:
        return str(self.value)
