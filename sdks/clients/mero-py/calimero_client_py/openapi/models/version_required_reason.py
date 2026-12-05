from enum import Enum


class VersionRequiredReason(str, Enum):
    NOTINSTALLED = "notInstalled"
    NOTVISIBLE = "notVisible"

    def __str__(self) -> str:
        return str(self.value)
