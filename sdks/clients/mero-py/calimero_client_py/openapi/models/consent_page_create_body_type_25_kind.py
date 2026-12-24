from enum import Enum


class ConsentPageCreateBodyType25Kind(str, Enum):
    SETBYTESEGRESS = "setBytesEgress"

    def __str__(self) -> str:
        return str(self.value)
