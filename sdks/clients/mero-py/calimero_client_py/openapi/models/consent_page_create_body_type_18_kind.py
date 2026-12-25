from enum import Enum


class ConsentPageCreateBodyType18Kind(str, Enum):
    SETALLAPPS = "setAllApps"

    def __str__(self) -> str:
        return str(self.value)
