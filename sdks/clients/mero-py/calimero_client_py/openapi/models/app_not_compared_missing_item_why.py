from enum import Enum


class AppNotComparedMissingItemWhy(str, Enum):
    NODIGESTS = "noDigests"
    NOTCOMPARABLE = "notComparable"

    def __str__(self) -> str:
        return str(self.value)
