#!/usr/bin/env python3
"""Unit tests for Winget and Scoop manifest renderers."""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WINGET_SCRIPT = ROOT / "packaging" / "winget" / "render-manifests.py"
SCOOP_SCRIPT = ROOT / "packaging" / "scoop" / "render-manifest.py"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


winget_mod = load_module("winget_render", WINGET_SCRIPT)
scoop_mod = load_module("scoop_render", SCOOP_SCRIPT)

SAMPLE_INSTALLER_SHA = "a1b2c3d4" * 8
SAMPLE_BINARY_SHA = "deadbeef" * 8


class WingetManifestTests(unittest.TestCase):
    def test_renders_all_three_manifests_with_expected_fields(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "out"
            written = winget_mod.render_manifests(
                version="0.2.0",
                sha256=SAMPLE_INSTALLER_SHA,
                release_date="2027-01-15",
                output_dir=out_dir,
            )
            self.assertEqual(
                [p.name for p in written],
                [
                    "P541M.Zeal.yaml",
                    "P541M.Zeal.installer.yaml",
                    "P541M.Zeal.locale.en-US.yaml",
                ],
            )

            version_yaml = (out_dir / "P541M.Zeal.yaml").read_text(encoding="utf-8")
            self.assertIn("PackageIdentifier: P541M.Zeal", version_yaml)
            self.assertIn("PackageVersion: 0.2.0", version_yaml)
            self.assertIn("ManifestVersion: 1.9.0", version_yaml)

            installer_yaml = (out_dir / "P541M.Zeal.installer.yaml").read_text(encoding="utf-8")
            self.assertIn("InstallerType: inno", installer_yaml)
            self.assertIn("Scope: user", installer_yaml)
            self.assertIn("Custom: /INSTALLSOURCE=winget", installer_yaml)
            self.assertIn("ProductCode: '{8E1C4B57-3A6F-4D2B-9C1E-5F7A0D4B2E96}_is1'", installer_yaml)
            self.assertIn(f"InstallerSha256: {SAMPLE_INSTALLER_SHA.upper()}", installer_yaml)
            self.assertIn(
                "InstallerUrl: https://github.com/P541M/zeal/releases/download/v0.2.0/zeal-0.2.0-setup.exe",
                installer_yaml,
            )
            self.assertIn("ReleaseDate: '2027-01-15'", installer_yaml)

            locale_yaml = (out_dir / "P541M.Zeal.locale.en-US.yaml").read_text(encoding="utf-8")
            self.assertIn("License: Apache-2.0 OR MIT", locale_yaml)
            self.assertIn("ReleaseNotesUrl: https://github.com/P541M/zeal/releases/tag/v0.2.0", locale_yaml)
            self.assertIn("winget upgrade P541M.Zeal", locale_yaml)

    def test_reads_sha256_from_sha256sums_and_strips_v_prefix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sums = Path(tmp) / "SHA256SUMS"
            sums.write_text(
                f"{SAMPLE_BINARY_SHA}  zeal-0.2.0-x86_64-pc-windows-msvc.exe\n"
                f"{SAMPLE_INSTALLER_SHA}  zeal-0.2.0-setup.exe\n",
                encoding="utf-8",
            )
            out_dir = Path(tmp) / "out"
            rc = winget_mod.main(
                [
                    "--version",
                    "v0.2.0",
                    "--sha256sums",
                    str(sums),
                    "--release-date",
                    "2027-01-15",
                    "--output-dir",
                    str(out_dir),
                ]
            )
            self.assertEqual(rc, 0)
            installer_yaml = (out_dir / "P541M.Zeal.installer.yaml").read_text(encoding="utf-8")
            self.assertIn(f"InstallerSha256: {SAMPLE_INSTALLER_SHA.upper()}", installer_yaml)

    def test_rejects_prerelease_bad_sha_bad_date_and_non_https_url(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "out"
            for bad_version in ("0.2.0-alpha.1", "0.2.0+build.5", "0.2", "nightly"):
                with self.assertRaises(winget_mod.ManifestError):
                    winget_mod.render_manifests(
                        version=bad_version,
                        sha256=SAMPLE_INSTALLER_SHA,
                        release_date="2027-01-15",
                        output_dir=out_dir,
                    )
            with self.assertRaises(winget_mod.ManifestError):
                winget_mod.render_manifests(
                    version="0.2.0",
                    sha256="not-a-sha",
                    release_date="2027-01-15",
                    output_dir=out_dir,
                )
            with self.assertRaises(winget_mod.ManifestError):
                winget_mod.render_manifests(
                    version="0.2.0",
                    sha256=SAMPLE_INSTALLER_SHA,
                    release_date="2027-02-30",
                    output_dir=out_dir,
                )
            for bad_url in (
                "http://example.com/zeal-setup.exe",
                "https://example.com/zeal-0.2.0-setup.exe",
                "https://github.com/P541M/zeal/releases/download/v0.1.0/zeal-0.2.0-setup.exe",
            ):
                with self.assertRaises(winget_mod.ManifestError):
                    winget_mod.render_manifests(
                        version="0.2.0",
                        sha256=SAMPLE_INSTALLER_SHA,
                        release_date="2027-01-15",
                        installer_url=bad_url,
                        output_dir=out_dir,
                    )

            sums = Path(tmp) / "SHA256SUMS"
            sums.write_text(
                f"{SAMPLE_INSTALLER_SHA}  zeal-0.2.0-setup.exe\n"
                f"{SAMPLE_BINARY_SHA}  zeal-0.2.0-setup.exe\n",
                encoding="utf-8",
            )
            with self.assertRaises(winget_mod.ManifestError):
                winget_mod.read_sha256_from_sums(sums, "zeal-0.2.0-setup.exe")


class ScoopManifestTests(unittest.TestCase):
    def test_renders_valid_json_with_install_source_marker(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sums = Path(tmp) / "SHA256SUMS"
            sums.write_text(
                f"{SAMPLE_BINARY_SHA.upper()}  zeal-0.2.0-x86_64-pc-windows-msvc.exe\n"
                f"{SAMPLE_INSTALLER_SHA}  zeal-0.2.0-setup.exe\n",
                encoding="utf-8",
            )
            out_path = Path(tmp) / "zeal.json"
            rc = scoop_mod.main(
                [
                    "--version",
                    "0.2.0",
                    "--sha256sums",
                    str(sums),
                    "--output",
                    str(out_path),
                ]
            )
            self.assertEqual(rc, 0)
            data = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(data["version"], "0.2.0")
            self.assertEqual(data["license"], "Apache-2.0 OR MIT")
            self.assertEqual(data["bin"], "zeal.exe")
            self.assertEqual(data["architecture"]["64bit"]["hash"], SAMPLE_BINARY_SHA.lower())
            self.assertEqual(
                data["architecture"]["64bit"]["url"],
                "https://github.com/P541M/zeal/releases/download/v0.2.0/"
                "zeal-0.2.0-x86_64-pc-windows-msvc.exe#/zeal.exe",
            )
            self.assertIn(".install-source", "\n".join(data["post_install"]))
            self.assertIn("scoop", "\n".join(data["post_install"]))
            self.assertEqual(data["checkver"]["github"], "https://github.com/P541M/zeal")
            self.assertEqual(data["autoupdate"]["hash"]["url"], "$baseurl/SHA256SUMS")

    def test_rejects_prerelease_and_invalid_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "zeal.json"
            with self.assertRaises(scoop_mod.ScoopManifestError):
                scoop_mod.render_manifest(
                    version="0.2.0-rc.1",
                    sha256=SAMPLE_BINARY_SHA,
                    output_path=out_path,
                )
            with self.assertRaises(scoop_mod.ScoopManifestError):
                scoop_mod.render_manifest(
                    version="0.2.0",
                    sha256="short",
                    output_path=out_path,
                )
            for bad_url in (
                "http://example.com/zeal.exe",
                "https://example.com/zeal-0.2.0-x86_64-pc-windows-msvc.exe#/zeal.exe",
                "https://github.com/P541M/zeal/releases/download/v0.1.0/zeal-0.2.0-x86_64-pc-windows-msvc.exe#/zeal.exe",
            ):
                with self.assertRaises(scoop_mod.ScoopManifestError):
                    scoop_mod.render_manifest(
                        version="0.2.0",
                        sha256=SAMPLE_BINARY_SHA,
                        binary_url=bad_url,
                        output_path=out_path,
                    )

            sums = Path(tmp) / "SHA256SUMS"
            sums.write_text(
                f"{SAMPLE_BINARY_SHA}  zeal-0.2.0-x86_64-pc-windows-msvc.exe\n"
                f"{SAMPLE_INSTALLER_SHA}  zeal-0.2.0-x86_64-pc-windows-msvc.exe\n",
                encoding="utf-8",
            )
            with self.assertRaises(scoop_mod.ScoopManifestError):
                scoop_mod.read_sha256_from_sums(sums, "zeal-0.2.0-x86_64-pc-windows-msvc.exe")


if __name__ == "__main__":
    unittest.main()
