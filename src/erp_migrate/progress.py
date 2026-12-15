"""Optional per-run progress, isolated from the migration and its receipts."""

from contextlib import contextmanager, suppress
from contextvars import ContextVar

_observer = ContextVar("migration_progress", default=None)


@contextmanager
def track(emit):
    """Observe (stage, alias, count) in this context until the block exits."""
    token = _observer.set(emit)
    try:
        yield
    finally:
        _observer.reset(token)


def report(stage, alias, count):
    """Counts restart for each company and alias. None marks normal completion."""
    observer = _observer.get()
    if observer is not None:
        # Failure of a display must neither roll back work nor mask engine errors.
        with suppress(Exception):
            observer(stage, alias, count)
