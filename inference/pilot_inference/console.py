"""The listeners' console: each line typed is a command, and q then Enter stops."""

from __future__ import annotations

from collections.abc import Callable, Iterator

QUIT = "q"


def commands(read: Callable[[], str] | None = None) -> Iterator[str]:
    """
    Each line typed, stripped, until q and Enter. `read` defaults to input().

    End of input raises EOFError, as input() does, so a caller with no console
    (the relay window starts the logger with none) can decide what that means.
    """
    # Looked up per call rather than bound as a default, so a patched input() is used.
    read = read or input
    while True:
        line = read().strip()
        if line.lower() == QUIT:
            return
        yield line
