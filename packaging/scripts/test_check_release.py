#!/usr/bin/env python3
"""Unit tests for packaging/scripts/check-release.py."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).with_name("check-release.py")
SPEC = importlib.util.spec_from_file_location("check_release", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
check_release = importlib.util.module_from_spec(SPEC)
sys.modules["check_release"] = check_release
SPEC.loader.exec_module(check_release)


def make_workspace(root: Path, version: str, lock_version: str | None = None) -> tuple[Path, Path]:
    lock_ver = version if lock_version is None else lock_version
    cargo_toml = root / "Cargo.toml"
    cargo_toml.write_text(
        f"""
[workspace]
members = ["crates/zeal-cli", "crates/zeal-update"]

[workspace.package]
version = "{version}"
""",
        encoding="utf-8",
    )
    for crate in ("zeal-cli", "zeal-update"):
        crate_dir = root / "crates" / crate
        crate_dir.mkdir(parents=True, exist_ok=True)
        (crate_dir / "Cargo.toml").write_text(
            f'[package]\nname = "{crate}"\nversion.workspace = true\n',
            encoding="utf-8",
        )
    cargo_lock = root / "Cargo.lock"
    cargo_lock.write_text(
        f"""
version = 4

[[package]]
name = "zeal-cli"
version = "{lock_ver}"

[[package]]
name = "zeal-update"
version = "{lock_ver}"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
""",
        encoding="utf-8",
    )
    return cargo_toml, cargo_lock


def run_git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


class InspectReleaseTests(unittest.TestCase):
    def test_unchanged_version_runs_nightly_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.1.0")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="ci_main",
                current_sha="bbbbbbb",
                latest_stable_tag="v0.1.0",
                existing_tag_sha="aaaaaaa",
                existing_release_published=True,
            )
            self.assertTrue(res["build_nightly"])
            self.assertFalse(res["build_stable"])
            self.assertIn("already published", str(res["stable_reason"]))

    def test_bumped_stable_version_runs_both_nightly_and_stable(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="ci_main",
                current_sha="ccccccc",
                latest_stable_tag="v0.1.0",
            )
            self.assertTrue(res["build_nightly"])
            self.assertTrue(res["build_stable"])
            self.assertFalse(res["resume_draft"])
            self.assertEqual(res["tag"], "v0.2.0")

    def test_first_release_without_prior_stable_runs_stable(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.1.0")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="ci_main",
                current_sha="1111111",
                latest_stable_tag="",
            )
            self.assertTrue(res["build_nightly"])
            self.assertTrue(res["build_stable"])
            self.assertIn("first stable draft", str(res["stable_reason"]))

    def test_prerelease_version_skips_stable(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0-rc.1")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="ci_main",
                current_sha="ddddddd",
                latest_stable_tag="v0.1.0",
            )
            self.assertTrue(res["build_nightly"])
            self.assertFalse(res["build_stable"])
            self.assertTrue(res["is_prerelease"])

    def test_downgrade_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.1.0")
            with self.assertRaises(check_release.ReleaseCheckError):
                check_release.inspect_release(
                    cargo_toml=toml_path,
                    cargo_lock=lock_path,
                    event_mode="ci_main",
                    current_sha="eeeeeee",
                    latest_stable_tag="v0.2.0",
                )

    def test_mismatched_cargo_lock_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0", lock_version="0.1.0")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "Cargo.lock"):
                check_release.inspect_release(
                    cargo_toml=toml_path,
                    cargo_lock=lock_path,
                    event_mode="ci_main",
                    current_sha="fffffff",
                    latest_stable_tag="v0.1.0",
                )

    def test_existing_stable_tag_same_sha_resumes_draft(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="ci_main",
                current_sha="abcdef123456",
                latest_stable_tag="v0.1.0",
                existing_tag_sha="abcdef123456",
                existing_release_draft=True,
                existing_release_published=False,
            )
            self.assertTrue(res["build_stable"])
            self.assertTrue(res["resume_draft"])

    def test_existing_stable_tag_different_sha_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "refusing to overwrite"):
                check_release.inspect_release(
                    cargo_toml=toml_path,
                    cargo_lock=lock_path,
                    event_mode="ci_main",
                    current_sha="111111111111",
                    latest_stable_tag="v0.1.0",
                    existing_tag_sha="222222222222",
                    existing_release_draft=True,
                    existing_release_published=False,
                )

    def test_tag_push_rejects_mismatched_tag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "does not match"):
                check_release.inspect_release(
                    cargo_toml=toml_path,
                    cargo_lock=lock_path,
                    event_mode="tag_push",
                    current_sha="1111111",
                    expected_tag="v0.3.0",
                )

    def test_manual_dispatch_is_dry_run_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            toml_path, lock_path = make_workspace(Path(tmp), "0.2.0")
            res = check_release.inspect_release(
                cargo_toml=toml_path,
                cargo_lock=lock_path,
                event_mode="manual",
                current_sha="1111111",
            )
            self.assertTrue(res["dry_run"])
            self.assertFalse(res["build_nightly"])
            self.assertFalse(res["build_stable"])


class NightlyRecencyTests(unittest.TestCase):
    def test_git_ancestry_skips_older_nightly_commit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            run_git(repo, "init")
            run_git(repo, "config", "user.email", "test@example.com")
            run_git(repo, "config", "user.name", "Test")
            (repo / "a.txt").write_text("1", encoding="utf-8")
            run_git(repo, "add", "a.txt")
            run_git(repo, "commit", "-m", "first")
            older = run_git(repo, "rev-parse", "HEAD")

            (repo / "a.txt").write_text("2", encoding="utf-8")
            run_git(repo, "add", "a.txt")
            run_git(repo, "commit", "-m", "second")
            newer = run_git(repo, "rev-parse", "HEAD")

            skip = check_release.check_nightly_recency(
                current_sha=older, existing_sha=newer, repo=repo
            )
            self.assertFalse(skip["should_publish"])

            allow = check_release.check_nightly_recency(
                current_sha=newer, existing_sha=older, repo=repo
            )
            self.assertTrue(allow["should_publish"])

    def test_compare_status_handles_ahead_behind_and_diverged(self) -> None:
        self.assertTrue(
            check_release.check_nightly_recency(
                current_sha="bbb", existing_sha="aaa", compare_status="ahead"
            )["should_publish"]
        )
        self.assertFalse(
            check_release.check_nightly_recency(
                current_sha="aaa", existing_sha="bbb", compare_status="behind"
            )["should_publish"]
        )
        self.assertFalse(
            check_release.check_nightly_recency(
                current_sha="ccc", existing_sha="bbb", compare_status="diverged"
            )["should_publish"]
        )
        self.assertTrue(
            check_release.check_nightly_recency(
                current_sha="bbb", existing_sha=""
            )["should_publish"]
        )


class ChecksumAndNotesTests(unittest.TestCase):
    def test_verify_checksums_accepts_valid_and_rejects_tampering(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_path = root / "zeal-0.2.0-x86_64-pc-windows-msvc.exe"
            setup_path = root / "zeal-0.2.0-setup.exe"
            bin_path.write_bytes(b"binary-bytes")
            setup_path.write_bytes(b"setup-bytes")
            sums = (
                f"{hashlib.sha256(b'binary-bytes').hexdigest()}  {bin_path.name}\n"
                f"{hashlib.sha256(b'setup-bytes').hexdigest()}  {setup_path.name}\n"
            )
            (root / "SHA256SUMS").write_text(sums, encoding="utf-8")

            verified = check_release.verify_checksums(root, [bin_path.name, setup_path.name])
            self.assertEqual(verified, sorted([bin_path.name, setup_path.name]))

            bin_path.write_bytes(b"tampered")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "checksum mismatch"):
                check_release.verify_checksums(root, [bin_path.name])

    def test_release_notes_disclose_signing_and_defender(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / "defender-scan-report.json"
            report.write_text(
                json.dumps(
                    {
                        "all_passed": True,
                        "scanned_at_utc": "2026-12-29T15:00:00Z",
                        "engine_version": "1.1.26110.12",
                        "signature_version": "1.469.15.0",
                        "signature_update_status": "updated",
                        "files": [
                            {
                                "file": "zeal-0.2.0-x86_64-pc-windows-msvc.exe",
                                "size_bytes": 1234,
                                "sha256": "a" * 64,
                                "exit_code": 0,
                                "passed": True,
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            unsigned_notes = check_release.build_release_notes(
                channel="stable",
                version="0.2.0",
                commit_sha="1234567890abcdef",
                build_date="2026-12-29",
                signed=False,
                defender_report=report,
                changes=["- Add feature (1234567)"],
            )
            self.assertIn("Unsigned", unsigned_notes)
            self.assertIn("1.469.15.0", unsigned_notes)
            self.assertIn("Passed", unsigned_notes)

            nightly_notes = check_release.build_release_notes(
                channel="nightly",
                version="0.2.0",
                commit_sha="1234567890abcdef",
                build_date="2026-12-29",
                signed=False,
                defender_report=report,
                changes=["- Nightly change (1234567)"],
            )
            self.assertIn("<!-- zeal-nightly-sha: 1234567890abcdef -->", nightly_notes)
            self.assertIn("not** marked as Latest", nightly_notes)

            self.assertNotIn("macOS code signing", unsigned_notes)
            macos_notes = check_release.build_release_notes(
                channel="stable",
                version="0.2.0",
                commit_sha="1234567890abcdef",
                build_date="2026-12-29",
                signed=True,
                defender_report=report,
                changes=["- Add feature (1234567)"],
                macos_signed=True,
            )
            self.assertIn("Developer ID signed and notarized", macos_notes)

    def test_sha_matches_rejects_short_prefixes_and_mismatched_full_shas(self) -> None:
        full_a = "a" * 40
        full_b = "a" * 39 + "b"
        self.assertTrue(check_release.sha_matches(full_a, full_a))
        self.assertFalse(check_release.sha_matches(full_a, full_b))
        self.assertTrue(check_release.sha_matches(full_a, "aaaaaaa"))
        self.assertFalse(check_release.sha_matches(full_a, "a"))
        self.assertFalse(check_release.sha_matches(full_a, "aaaaaa"))
        self.assertFalse(check_release.sha_matches("zzzzzzz", "zzzzzzz"))

    def test_verify_checksums_rejects_duplicates_colons_and_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_path = root / "zeal-0.2.0-x86_64-pc-windows-msvc.exe"
            bin_path.write_bytes(b"ok")
            digest = hashlib.sha256(b"ok").hexdigest()

            (root / "SHA256SUMS").write_text(
                f"{digest}  {bin_path.name}\n{digest}  {bin_path.name}\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "duplicate"):
                check_release.verify_checksums(root, [bin_path.name])

            (root / "SHA256SUMS").write_text(
                f"{digest}  C:evil.exe\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "unsafe filename"):
                check_release.verify_checksums(root)

            outside = Path(tmp) / "outside.exe"
            outside.write_bytes(b"ok")
            link = root / "link.exe"
            try:
                link.symlink_to(outside)
            except OSError:
                # Windows without Developer Mode / symlink privilege skips symlink creation.
                return
            (root / "SHA256SUMS").write_text(f"{digest}  link.exe\n", encoding="utf-8")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "symlink"):
                check_release.verify_checksums(root)

    def test_collect_git_changes_rejects_leading_dash_refs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "--since-ref"):
                check_release.collect_git_changes(Path(tmp), "--exec=evil", "HEAD")
            with self.assertRaisesRegex(check_release.ReleaseCheckError, "--to-ref"):
                check_release.collect_git_changes(Path(tmp), "", "--all")


if __name__ == "__main__":
    unittest.main()
