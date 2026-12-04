from enum import Enum


class CapabilityCardFileGrantsItem(str, Enum):
    EXPORT = "export"

    def __str__(self) -> str:
        return str(self.value)
