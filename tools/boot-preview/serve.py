#!/usr/bin/env python3
"""Zero-dependency offline HTTP server for Malrynth Boot & Recovery Preview Studio.

Binds strictly to loopback (127.0.0.1) so the preview runs locally on Windows and Linux
with proper ES module MIME types and zero external network access.
"""

from __future__ import annotations

import argparse
import functools
import http.server
import mimetypes
import socketserver
import webbrowser
from pathlib import Path

PREVIEW_DIR = Path(__file__).resolve().parent


class BootPreviewHandler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".mjs": "text/javascript; charset=utf-8",
        ".js": "text/javascript; charset=utf-8",
        ".css": "text/css; charset=utf-8",
        ".svg": "image/svg+xml",
        ".json": "application/json; charset=utf-8",
    }

    def end_headers(self) -> None:
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        if not getattr(self.server, "quiet", False):
            super().log_message(format, *args)


def create_server(port: int = 0, quiet: bool = False) -> socketserver.TCPServer:
    mimetypes.add_type("text/javascript", ".mjs")
    handler = functools.partial(BootPreviewHandler, directory=str(PREVIEW_DIR))
    socketserver.TCPServer.allow_reuse_address = True
    httpd = socketserver.TCPServer(("127.0.0.1", port), handler)
    httpd.quiet = quiet  # type: ignore[attr-defined]
    return httpd


def main() -> int:
    parser = argparse.ArgumentParser(description="Serve Malrynth Boot & Recovery Preview offline.")
    parser.add_argument("--port", type=int, default=4173, help="Loopback port (default: 4173)")
    parser.add_argument("--open", action="store_true", help="Open default browser automatically")
    parser.add_argument("--quiet", action="store_true", help="Suppress request logs")
    args = parser.parse_args()

    httpd = create_server(port=args.port, quiet=args.quiet)
    actual_port = httpd.server_address[1]
    url = f"http://127.0.0.1:{actual_port}/"
    print(f"Malrynth Boot Preview serving offline at {url} (Ctrl+C to stop)")
    if args.open:
        webbrowser.open(url)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped Malrynth Boot Preview server.")
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
