from enum import Enum


class UndoPartFilesState(str, Enum):
    CHECKED = "checked"
    MISSING = "missing"
    NOTCHECKED = "notChecked"
    READING = "reading"
    WAITING = "waiting"

    def __str__(self) -> str:
        return str(self.value)
