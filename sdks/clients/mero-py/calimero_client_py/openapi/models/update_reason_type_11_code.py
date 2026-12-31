from enum import Enum


class UpdateReasonType11Code(str, Enum):
    EMBEDADDED = "embedAdded"

    def __str__(self) -> str:
        return str(self.value)
