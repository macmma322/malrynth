"""Malrynth Developer Tooling for Windows."""

import os

# Windows otherwise resolves a bare "git" or "cargo" from the current directory before PATH.
os.environ["NoDefaultCurrentDirectoryInExePath"] = "1"

__version__ = "0.1.0-spike"
