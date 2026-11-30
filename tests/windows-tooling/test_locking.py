"""Regression tests for shared build-output serialization."""

from __future__ import annotations

import sys
import threading
import time
import unittest
from pathlib import Path

_tools_dir = Path(__file__).resolve().parents[2] / "tools" / "windows"
if str(_tools_dir) not in sys.path:
    sys.path.insert(0, str(_tools_dir))

from malrynth_tooling.locking import shared_build_lock


class TestLocking(unittest.TestCase):
    def test_shared_build_lock_serializes_threads(self) -> None:
        root = Path(__file__).resolve().parents[2] / "build" / "lock-test-root"
        root.mkdir(parents=True, exist_ok=True)
        active = 0
        maximum = 0
        guard = threading.Lock()

        def worker() -> None:
            nonlocal active, maximum
            with shared_build_lock(root):
                with guard:
                    active += 1
                    maximum = max(maximum, active)
                time.sleep(0.05)
                with guard:
                    active -= 1

        threads = [threading.Thread(target=worker) for _ in range(3)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()

        self.assertEqual(maximum, 1)


if __name__ == "__main__":
    unittest.main()
