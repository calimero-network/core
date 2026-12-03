from enum import Enum


class UpdateReasonType9Code(str, Enum):
    UNCLASSIFIED = "unclassified"

    def __str__(self) -> str:
        return str(self.value)
