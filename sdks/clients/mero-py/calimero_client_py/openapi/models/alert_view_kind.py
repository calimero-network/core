from enum import Enum


class AlertViewKind(str, Enum):
    APIKEYCREATED = "apiKeyCreated"
    PASSKEYADDED = "passkeyAdded"
    PASSKEYREMOVALCANCELLED = "passkeyRemovalCancelled"
    PASSKEYREMOVALPENDING = "passkeyRemovalPending"
    PASSKEYREMOVED = "passkeyRemoved"
    RECOVERYCANCELLED = "recoveryCancelled"
    RECOVERYCODECHANGECANCELLED = "recoveryCodeChangeCancelled"
    RECOVERYCODECHANGEPENDING = "recoveryCodeChangePending"
    RECOVERYCODEREMOVED = "recoveryCodeRemoved"
    RECOVERYCODEREPLACED = "recoveryCodeReplaced"
    RECOVERYCODESET = "recoveryCodeSet"
    RECOVERYFINISHED = "recoveryFinished"
    RECOVERYSTARTED = "recoveryStarted"

    def __str__(self) -> str:
        return str(self.value)
