from enum import Enum


class UpdateReasonType8Code(str, Enum):
    BYTESEGRESS = "bytesEgress"

    def __str__(self) -> str:
        return str(self.value)
