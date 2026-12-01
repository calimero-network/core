from enum import Enum


class CapabilityCardFileGrantsItem(str, Enum):
    EXPORT = "export"
    PUBLIC = "public"

    def __str__(self) -> str:
        return str(self.value)
