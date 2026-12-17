from enum import Enum


class VersionRequiredReason(str, Enum):
    NOTINSTALLED = "notInstalled"

    def __str__(self) -> str:
        return str(self.value)
