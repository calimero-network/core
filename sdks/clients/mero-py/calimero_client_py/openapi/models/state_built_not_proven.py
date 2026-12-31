from enum import Enum


class StateBuiltNotProven(str, Enum):
    NOPACK = "noPack"
    REPLICASDIFFER = "replicasDiffer"
    TOOFEW = "tooFew"

    def __str__(self) -> str:
        return str(self.value)
