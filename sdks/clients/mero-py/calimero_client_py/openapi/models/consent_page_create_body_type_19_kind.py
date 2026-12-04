from enum import Enum


class ConsentPageCreateBodyType19Kind(str, Enum):
    CREATEPUBLICLINK = "createPublicLink"

    def __str__(self) -> str:
        return str(self.value)
