from enum import Enum


class UpdateReasonType9Code(str, Enum):
    BYTESEGRESS = "bytesEgress"

    def __str__(self) -> str:
        return str(self.value)
