class Error(Exception):
    """A fork that did not work out. Braid's arrays are as they were before it."""


class Conflict(Error):
    """Several copies changed one element of an array that does not add up."""

    def __init__(self, array, index, copies):
        self.array, self.index, self.copies = array, index, copies
        place = ", ".join(map(str, index))
        who = ", ".join(map(str, copies[:-1])) + f" and {copies[-1]}"
        all = "both" if len(copies) == 2 else "all"
        super().__init__(f"copies {who} {all} changed {array}[{place}]")


class CopyFailed(Error):
    """A copy raised an exception. Its traceback is in the message."""

    def __init__(self, copy, message):
        self.copy = copy
        super().__init__(f"copy {copy} failed:\n{message}")


class CopyLost(Error):
    """A copy ended without a word, or took too long."""

    def __init__(self, copy, why):
        self.copy = copy
        super().__init__(f"copy {copy} {why}")
