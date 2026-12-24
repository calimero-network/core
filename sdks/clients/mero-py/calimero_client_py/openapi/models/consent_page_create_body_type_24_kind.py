from enum import Enum


class ConsentPageCreateBodyType24Kind(str, Enum):
    REVOKEPUBLICLINK = "revokePublicLink"

    def __str__(self) -> str:
        return str(self.value)
