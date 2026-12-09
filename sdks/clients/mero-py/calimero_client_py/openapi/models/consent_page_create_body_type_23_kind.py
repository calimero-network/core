from enum import Enum


class ConsentPageCreateBodyType23Kind(str, Enum):
    REVOKEPUBLICLINK = "revokePublicLink"

    def __str__(self) -> str:
        return str(self.value)
