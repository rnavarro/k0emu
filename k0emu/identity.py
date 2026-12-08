"""Content identity of the emulator a run uses, for test-bench cache keys."""

import hashlib
import os


def build_digest(native_library=None):
    """sha256 hex digest over k0emu's Python sources and, when a native core
    library is in use, its bytes.

    Python sources: every .py under the k0emu package (tests excluded),
    hashed as (relative path, sha256 of the bytes), in sorted order.

    Native library: `native_library`, else $K0EMU_NATIVE if set and
    $K0EMU_PYTHON does not force the Python core (as Processor does).  Its bytes
    are added after a "native" marker; with no library, a "python" marker is
    added instead, so the two kinds of run never share a digest.

    Any change to either changes the digest, so a cache keyed on it can never
    replay a verdict reached with another build.  An unreadable library
    raises OSError: a key that cannot be built must not be built.
    """
    digest = hashlib.sha256()
    root = os.path.dirname(os.path.abspath(__file__))
    for walk_root, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d not in ("__pycache__", "tests"))
        for name in sorted(files):
            if not name.endswith(".py"):
                continue
            full = os.path.join(walk_root, name)
            digest.update(os.path.relpath(full, root).encode("utf-8") + b"\0")
            with open(full, "rb") as fh:
                digest.update(hashlib.sha256(fh.read()).digest())
    path = native_library
    if path is None and os.environ.get("K0EMU_PYTHON", "") in ("", "0"):
        path = os.environ.get("K0EMU_NATIVE")
    if path:
        digest.update(b"native\0")
        with open(path, "rb") as fh:
            digest.update(hashlib.sha256(fh.read()).digest())
    else:
        digest.update(b"python\0")
    return digest.hexdigest()
