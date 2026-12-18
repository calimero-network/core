from enum import Enum


class AccountPageCreateBodyMode(str, Enum):
    SIGNIN = "signIn"
    SIGNUP = "signUp"

    def __str__(self) -> str:
        return str(self.value)
