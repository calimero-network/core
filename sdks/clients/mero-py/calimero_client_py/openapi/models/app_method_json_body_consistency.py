from enum import Enum


class AppMethodJsonBodyConsistency(str, Enum):
    STALE = "stale"
    STRONG = "strong"

    def __str__(self) -> str:
        return str(self.value)
