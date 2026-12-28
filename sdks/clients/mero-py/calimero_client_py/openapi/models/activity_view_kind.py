from enum import Enum


class ActivityViewKind(str, Enum):
    APPROVAL = "approval"
    CHANGEAPPLIED = "changeApplied"
    CHANGECANCELLED = "changeCancelled"
    CHANGESTARTED = "changeStarted"
    PASSKEYADDED = "passkeyAdded"
    RECOVERYSTARTED = "recoveryStarted"
    SIGNIN = "signIn"

    def __str__(self) -> str:
        return str(self.value)
