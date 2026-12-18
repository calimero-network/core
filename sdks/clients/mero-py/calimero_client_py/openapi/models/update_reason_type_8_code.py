from enum import Enum


class UpdateReasonType8Code(str, Enum):
    MOVESLINEAGE = "movesLineage"

    def __str__(self) -> str:
        return str(self.value)
