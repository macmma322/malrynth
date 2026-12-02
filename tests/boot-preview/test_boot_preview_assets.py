"""Automated asset provenance, localization, contrast, and loopback server tests
for Malrynth Boot & Recovery Offline Preview (`tools/boot-preview`)."""

from __future__ import annotations

import json
import re
import sys
import threading
import unittest
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PREVIEW_ROOT = REPO_ROOT / "tools" / "boot-preview"
sys.path.insert(0, str(PREVIEW_ROOT))

import serve as boot_preview_serve  # noqa: E402


def _flatten_keys(obj: dict, prefix: str = "") -> list[str]:
    keys: list[str] = []
    for key, value in obj.items():
        full = f"{prefix}.{key}" if prefix else key
        if isinstance(value, dict):
            keys.extend(_flatten_keys(value, full))
        else:
            keys.append(full)
    return sorted(keys)


def _luminance(hex_color: str) -> float:
    clean = hex_color.lstrip("#")
    channels = [int(clean[i : i + 2], 16) / 255.0 for i in (0, 2, 4)]
    linear = [c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4 for c in channels]
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]


def _contrast(hex_a: str, hex_b: str) -> float:
    la, lb = _luminance(hex_a), _luminance(hex_b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)


class BootPreviewAssetAndContractTests(unittest.TestCase):
    def test_asset_manifest_and_provisional_svgs_are_valid(self) -> None:
        manifest_path = PREVIEW_ROOT / "assets" / "assets-manifest.json"
        self.assertTrue(manifest_path.is_file())
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest["manifestVersion"], 1)
        self.assertGreaterEqual(len(manifest["assets"]), 3)

        for entry in manifest["assets"]:
            self.assertEqual(entry["status"], "provisional-argon-r0")
            self.assertEqual(entry["thirdPartyDependencies"], [])
            asset_file = PREVIEW_ROOT / entry["path"]
            self.assertTrue(asset_file.is_file(), f"Missing asset {asset_file}")
            svg_text = asset_file.read_text(encoding="utf-8")
            root = ET.fromstring(svg_text)
            self.assertTrue(root.tag.endswith("svg"))
            self.assertEqual(root.attrib.get("viewBox"), entry["viewBox"])
            # Localization rule: never embed text inside emblem artwork.
            text_nodes = [el for el in root.iter() if el.tag.endswith("text")]
            self.assertEqual(text_nodes, [], f"Embedded <text> forbidden in {entry['path']}")

    def test_en_and_bg_locales_match_keys_and_have_cyrillic(self) -> None:
        en = json.loads((PREVIEW_ROOT / "locales" / "en.json").read_text(encoding="utf-8"))
        bg = json.loads((PREVIEW_ROOT / "locales" / "bg.json").read_text(encoding="utf-8"))
        en_keys = _flatten_keys(en)
        bg_keys = _flatten_keys(bg)
        self.assertEqual(en_keys, bg_keys)
        self.assertGreater(len(en_keys), 80)

        bg_blob = json.dumps(bg, ensure_ascii=False)
        cyrillic_chars = re.findall(r"[\u0400-\u04FF]", bg_blob)
        self.assertGreater(len(cyrillic_chars), 500, "Bulgarian catalog must contain real Cyrillic copy")

    def test_token_contrast_ratios_meet_wcag_aa_and_aaa(self) -> None:
        tokens_src = (PREVIEW_ROOT / "src" / "tokens.mjs").read_text(encoding="utf-8")
        # Verify key documented palette values directly from tokens.mjs.
        for hex_token in ("#0D0F13", "#16191F", "#ECEFF3", "#A7B0BC", "#8A94A3", "#D2B484", "#6E2228"):
            self.assertIn(hex_token, tokens_src)

        self.assertGreaterEqual(_contrast("#ECEFF3", "#0D0F13"), 15.0)
        self.assertGreaterEqual(_contrast("#A7B0BC", "#16191F"), 7.0)
        self.assertGreaterEqual(_contrast("#8A94A3", "#16191F"), 5.0)
        self.assertGreaterEqual(_contrast("#FFFFFF", "#6E2228"), 8.0)
        self.assertGreaterEqual(_contrast("#FFFFFF", "#000000"), 20.0)

    def test_loopback_server_serves_modules_and_locales(self) -> None:
        httpd = boot_preview_serve.create_server(port=0, quiet=True)
        port = httpd.server_address[1]
        thread = threading.Thread(target=httpd.serve_forever, daemon=True)
        thread.start()
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/index.html", timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                body = resp.read().decode("utf-8")
                self.assertIn("Malrynth Boot", body)

            with urllib.request.urlopen(
                f"http://127.0.0.1:{port}/src/event_contract.mjs", timeout=5
            ) as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn("javascript", resp.headers.get("Content-Type", ""))

            with urllib.request.urlopen(
                f"http://127.0.0.1:{port}/locales/bg.json", timeout=5
            ) as resp:
                self.assertEqual(resp.status, 200)
                data = json.loads(resp.read().decode("utf-8"))
                self.assertEqual(data["meta"]["locale"], "bg")
        finally:
            httpd.shutdown()
            httpd.server_close()
            thread.join(timeout=3)


if __name__ == "__main__":
    unittest.main()
