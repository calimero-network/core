from enum import Enum


class DeploymentSignUpPolicy(str, Enum):
    NONE = "none"
    OPEN = "open"

    def __str__(self) -> str:
        return str(self.value)
