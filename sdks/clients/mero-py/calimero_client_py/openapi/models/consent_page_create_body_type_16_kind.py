from enum import Enum


class ConsentPageCreateBodyType16Kind(str, Enum):
    ADDAPPS = "addApps"

    def __str__(self) -> str:
        return str(self.value)
