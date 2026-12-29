#!/usr/bin/env python3
"""Unit tests for packaging/homebrew/render-cask.py and zeal.rb.template."""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("render_cask", HERE / "render-cask.py")
assert SPEC and SPEC.loader
render_cask_mod = importlib.util.module_from_spec(SPEC)
sys.modules["render_cask"] = render_cask_mod
SPEC.loader.exec_module(render_cask_mod)

VALID_SHA_UPPER = "A" * 32 + "0123456789ABCDEF" * 2
VALID_SHA_LOWER = VALID_SHA_UPPER.lower()


class RenderCaskTests(unittest.TestCase):
    def test_renders_valid_stable_cask(self) -> None:
        rendered = render_cask_mod.render_cask("0.2.0", VALID_SHA_UPPER)
        self.assertIn('cask "zeal" do', rendered)
        self.assertIn('version "0.2.0"', rendered)
        self.assertIn(f'sha256 "{VALID_SHA_LOWER}"', rendered)
        self.assertIn(
            'url "https://github.com/P541M/zeal/releases/download/v#{version}/Zeal-#{version}-aarch64-apple-darwin.dmg"',
            rendered,
        )
        self.assertIn("depends_on arch: :arm64", rendered)
        self.assertIn('depends_on macos: ">= :ventura"', rendered)
        self.assertIn('app "Zeal.app"', rendered)
        self.assertIn('binary "#{appdir}/Zeal.app/Contents/MacOS/zeal", target: "zeal"', rendered)
        self.assertIn('require "fileutils"', rendered)
        self.assertIn('delete: "~/.local/state/zeal/.install-source"', rendered)
        self.assertIn(".install-source", rendered)
        self.assertIn('"homebrew\\n"', rendered)
        self.assertIn('"~/.config/zeal"', rendered)
        self.assertIn('"~/.local/state/zeal"', rendered)
        self.assertNotIn("@VERSION@", rendered)
        self.assertNotIn("@SHA256@", rendered)
        self.assertNotIn("\r\n", rendered)

    def test_rejects_prerelease_and_invalid_versions(self) -> None:
        for bad in [
            "0.2.0-nightly.1",
            "0.2.0-rc.1",
            "0.2.0-alpha",
            "0.2.0+build.1",
            "v0.2.0",
            "0.2",
            "01.2.0",
            "",
        ]:
            with self.subTest(version=bad):
                with self.assertRaises(render_cask_mod.CaskRenderError):
                    render_cask_mod.render_cask(bad, VALID_SHA_LOWER)

    def test_rejects_invalid_sha256(self) -> None:
        for bad in [
            "",
            "abc123",
            "g" * 64,
            "a" * 63,
            "a" * 65,
            "a" * 63 + " ",
        ]:
            with self.subTest(sha256=bad):
                with self.assertRaises(render_cask_mod.CaskRenderError):
                    render_cask_mod.render_cask("0.2.0", bad)

    def test_custom_url_validation(self) -> None:
        good_url = "https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0-aarch64-apple-darwin.dmg"
        rendered = render_cask_mod.render_cask("0.2.0", VALID_SHA_LOWER, url=good_url)
        self.assertIn(f'url "{good_url}"', rendered)

        for bad_url in [
            "https://evil.example/Zeal-0.2.0-aarch64-apple-darwin.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.1.9/Zeal-0.1.9-aarch64-apple-darwin.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.2.0/zeal-0.2.0-aarch64-apple-darwin.zip",
            "http://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0-aarch64-apple-darwin.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0-#{`id`}.dmg",
            'https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0-".dmg',
            "https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0-\\n.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal 0.2.0.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.2.0/Zeal-0.2.0\x00.dmg",
            "https://github.com/P541M/zeal/releases/download/v0.2.0/../v0.1.9/Zeal-0.1.9.dmg",
        ]:
            with self.subTest(url=bad_url):
                with self.assertRaises(render_cask_mod.CaskRenderError):
                    render_cask_mod.render_cask("0.2.0", VALID_SHA_LOWER, url=bad_url)

    def test_ruby_block_balance(self) -> None:
        rendered = render_cask_mod.render_cask("0.2.0", VALID_SHA_LOWER)
        opens = sum(
            1
            for line in rendered.splitlines()
            if line.strip().endswith(" do") or line.strip() == "do"
        )
        closes = sum(1 for line in rendered.splitlines() if line.strip() == "end")
        self.assertGreaterEqual(opens, 3)
        self.assertEqual(opens, closes)

    def test_cli_writes_lf_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "zeal.rb"
            rc = render_cask_mod.main(
                ["--version", "0.2.0", "--sha256", VALID_SHA_UPPER, "--output", str(out)]
            )
            self.assertEqual(rc, 0)
            raw = out.read_bytes()
            self.assertNotIn(b"\r\n", raw)
            self.assertIn(b'version "0.2.0"', raw)


if __name__ == "__main__":
    unittest.main()
