from enum import Enum


class AccountChangeType0Kind(str, Enum):
    REMOVEPASSKEY = "removePasskey"

    def __str__(self) -> str:
        return str(self.value)
