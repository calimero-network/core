from enum import Enum


class AccountChangeType1Kind(str, Enum):
    RECOVERYCODE = "recoveryCode"

    def __str__(self) -> str:
        return str(self.value)
