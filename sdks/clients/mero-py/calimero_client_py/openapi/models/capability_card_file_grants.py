from enum import Enum


class CapabilityCardFileGrants(str, Enum):
    EXPORT = "export"

    def __str__(self) -> str:
        return str(self.value)
