from enum import Enum


class UpgradeRunPageItemsItemStatus(str, Enum):
    DONE = "done"
    FAILED = "failed"
    PENDING = "pending"

    def __str__(self) -> str:
        return str(self.value)
