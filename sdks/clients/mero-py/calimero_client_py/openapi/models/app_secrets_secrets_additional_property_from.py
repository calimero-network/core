from enum import Enum


class AppSecretsSecretsAdditionalPropertyFrom(str, Enum):
    DEPLOYMENT = "deployment"

    def __str__(self) -> str:
        return str(self.value)
