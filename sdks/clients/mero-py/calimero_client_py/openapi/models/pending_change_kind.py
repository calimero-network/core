from enum import Enum


class PendingChangeKind(str, Enum):
    REMOVEPASSKEY = "removePasskey"
    REMOVERECOVERYCODE = "removeRecoveryCode"
    REPLACERECOVERYCODE = "replaceRecoveryCode"

    def __str__(self) -> str:
        return str(self.value)
