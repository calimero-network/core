from enum import Enum


class GrantType4Kind(str, Enum):
    SITE = "site"

    def __str__(self) -> str:
        return str(self.value)
