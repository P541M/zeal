#!/usr/bin/env python3
"""Release decision, consistency, checksum, and release-notes helper (stdlib only)."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)
SHA256_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})  (.+)$")


class ReleaseCheckError(ValueError):
    """Raised when a release invariant fails."""


@dataclass(frozen=True, order=True)
class CoreVersion:
    major: int
    minor: int
    patch: int


@dataclass(frozen=True)
class ParsedVersion:
    raw: str
    core: CoreVersion
    prerelease: str
    build: str

    @property
    def is_prerelease(self) -> bool:
        return bool(self.prerelease)


def parse_version(raw: str, *, allow_v_prefix: bool = False) -> ParsedVersion:
    text = raw.strip()
    if allow_v_prefix and text.startswith("v"):
        text = text[1:]
    match = SEMVER_RE.match(text)
    if not match:
        raise ReleaseCheckError(f"invalid semver version: {raw!r}")
    major, minor, patch, pre, build = match.groups()
    return ParsedVersion(
        raw=text,
        core=CoreVersion(int(major), int(minor), int(patch)),
        prerelease=pre or "",
        build=build or "",
    )


def parse_bool(raw: str | bool | None) -> bool:
    if isinstance(raw, bool):
        return raw
    if raw is None:
        return False
    return raw.strip().lower() in {"1", "true", "yes"}


def read_workspace_info(cargo_toml: Path) -> tuple[str, list[str]]:
    if not cargo_toml.is_file():
        raise ReleaseCheckError(f"Cargo.toml not found: {cargo_toml}")
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    workspace = data.get("workspace") or {}
    pkg = workspace.get("package") or {}
    version = pkg.get("version")
    if not isinstance(version, str) or not version.strip():
        raise ReleaseCheckError("missing [workspace.package].version in Cargo.toml")
    members = workspace.get("members") or []
    crate_names: list[str] = []
    root = cargo_toml.parent
    for member in members:
        member_toml = root / member / "Cargo.toml"
        if not member_toml.is_file():
            raise ReleaseCheckError(f"workspace member manifest missing: {member_toml}")
        member_data = tomllib.loads(member_toml.read_text(encoding="utf-8"))
        name = (member_data.get("package") or {}).get("name")
        if not isinstance(name, str) or not name:
            raise ReleaseCheckError(f"missing [package].name in {member_toml}")
        crate_names.append(name)
    return version.strip(), crate_names


def verify_cargo_lock(cargo_lock: Path, expected_version: str, workspace_crates: list[str]) -> None:
    if not cargo_lock.is_file():
        raise ReleaseCheckError(f"Cargo.lock not found: {cargo_lock}")
    data = tomllib.loads(cargo_lock.read_text(encoding="utf-8"))
    lock_versions: dict[str, list[str]] = {}
    for pkg in data.get("package") or []:
        name = pkg.get("name")
        version = pkg.get("version")
        if isinstance(name, str) and isinstance(version, str) and "source" not in pkg:
            lock_versions.setdefault(name, []).append(version)

    mismatches: list[str] = []
    for name in workspace_crates:
        versions = lock_versions.get(name)
        if not versions:
            mismatches.append(f"{name}: missing from Cargo.lock")
        elif versions != [expected_version]:
            mismatches.append(
                f"{name}: Cargo.lock has {', '.join(versions)}, expected {expected_version}"
            )
    if mismatches:
        raise ReleaseCheckError("Cargo.lock version mismatch: " + "; ".join(mismatches))


def sha_matches(a: str, b: str) -> bool:
    left = a.strip().lower()
    right = b.strip().lower()
    if not left or not right:
        return False
    hex_chars = set("0123456789abcdef")
    if not set(left) <= hex_chars or not set(right) <= hex_chars:
        return False
    if len(left) == 40 and len(right) == 40:
        return left == right
    if min(len(left), len(right)) < 7:
        return False
    return left.startswith(right) or right.startswith(left)


def inspect_release(
    *,
    cargo_toml: Path,
    cargo_lock: Path,
    event_mode: str = "ci_main",
    current_sha: str = "",
    expected_tag: str = "",
    latest_stable_tag: str = "",
    existing_tag_sha: str = "",
    existing_release_draft: bool = False,
    existing_release_published: bool = False,
) -> dict[str, object]:
    raw_version, workspace_crates = read_workspace_info(cargo_toml)
    parsed = parse_version(raw_version)
    verify_cargo_lock(cargo_lock, parsed.raw, workspace_crates)

    tag = f"v{parsed.raw}"
    if expected_tag and expected_tag.strip() != tag:
        raise ReleaseCheckError(
            f"tag {expected_tag.strip()!r} does not match workspace version {tag!r}"
        )

    latest_parsed: ParsedVersion | None = None
    if latest_stable_tag.strip():
        latest_parsed = parse_version(latest_stable_tag, allow_v_prefix=True)
        if latest_parsed.is_prerelease:
            raise ReleaseCheckError(
                f"latest stable tag must not be a prerelease: {latest_stable_tag!r}"
            )

    result: dict[str, object] = {
        "version": parsed.raw,
        "tag": tag,
        "is_prerelease": parsed.is_prerelease,
        "event_mode": event_mode,
        "dry_run": event_mode == "manual",
        "build_nightly": False,
        "build_stable": False,
        "resume_draft": False,
        "stable_reason": "",
    }

    if event_mode == "manual":
        result["stable_reason"] = "manual workflow_dispatch runs dry-run builds only"
        return result

    if event_mode == "ci_main":
        result["build_nightly"] = True

    if parsed.is_prerelease:
        result["stable_reason"] = f"version {parsed.raw} is a prerelease"
        return result

    if parsed.build:
        raise ReleaseCheckError(
            f"stable version {parsed.raw!r} must not include semver build metadata"
        )

    if latest_parsed is not None and parsed.core < latest_parsed.core:
        raise ReleaseCheckError(
            f"workspace version {parsed.raw} is older than latest stable {latest_stable_tag.strip()}"
        )

    existing_tag_sha = existing_tag_sha.strip()
    current_sha = current_sha.strip()

    if existing_release_published:
        if event_mode == "ci_main" and latest_parsed is not None and parsed.core == latest_parsed.core:
            result["stable_reason"] = f"version {parsed.raw} is already published as {tag}"
            return result
        raise ReleaseCheckError(f"stable release {tag} is already published; refusing to overwrite")

    if latest_parsed is not None and parsed.core == latest_parsed.core:
        if event_mode == "ci_main":
            result["stable_reason"] = f"version {parsed.raw} equals latest stable {latest_stable_tag.strip()}"
            return result
        raise ReleaseCheckError(
            f"version {parsed.raw} is not greater than latest stable {latest_stable_tag.strip()}"
        )

    if existing_tag_sha:
        if current_sha and sha_matches(existing_tag_sha, current_sha):
            result["build_stable"] = True
            result["resume_draft"] = True
            if existing_release_draft:
                result["stable_reason"] = f"resuming draft release {tag} at {current_sha[:7]}"
            else:
                result["stable_reason"] = f"reusing existing tag {tag} at matching commit {current_sha[:7]}"
            return result
        raise ReleaseCheckError(
            f"tag {tag} already exists at {existing_tag_sha[:12]}, refusing to overwrite for {current_sha[:12] or 'unknown'}"
        )

    result["build_stable"] = True
    if latest_parsed is None:
        result["stable_reason"] = f"no published stable release yet; preparing first stable draft {tag}"
    else:
        result["stable_reason"] = f"version increased from {latest_parsed.raw} to {parsed.raw}"
    return result


def check_nightly_recency(
    *,
    current_sha: str,
    existing_sha: str,
    compare_status: str = "",
    repo: Path | None = None,
) -> dict[str, object]:
    current = current_sha.strip()
    existing = existing_sha.strip()
    if not current:
        raise ReleaseCheckError("current commit SHA is required")

    if not existing:
        return {"should_publish": True, "reason": "no existing nightly release"}

    if sha_matches(current, existing):
        return {"should_publish": True, "reason": "same commit as existing nightly (safe retry)"}

    status = compare_status.strip().lower()
    if status:
        if status == "ahead":
            return {"should_publish": True, "reason": f"{current[:7]} is ahead of nightly {existing[:7]}"}
        if status == "identical":
            return {"should_publish": True, "reason": "same commit as existing nightly"}
        if status == "behind":
            return {
                "should_publish": False,
                "reason": f"{current[:7]} is older than existing nightly {existing[:7]}",
            }
        return {
            "should_publish": False,
            "reason": f"compare status {status!r} between nightly {existing[:7]} and {current[:7]}; refusing to overwrite",
        }

    if repo is None:
        raise ReleaseCheckError("either --compare-status or a git repository is required")

    def is_ancestor(older: str, newer: str) -> bool | None:
        proc = subprocess.run(
            ["git", "-C", str(repo), "merge-base", "--is-ancestor", older, newer],
            check=False,
            capture_output=True,
        )
        if proc.returncode == 0:
            return True
        if proc.returncode == 1:
            return False
        return None

    existing_before_current = is_ancestor(existing, current)
    if existing_before_current is True:
        return {"should_publish": True, "reason": f"{current[:7]} descends from nightly {existing[:7]}"}

    current_before_existing = is_ancestor(current, existing)
    if current_before_existing is True:
        return {
            "should_publish": False,
            "reason": f"{current[:7]} is older than existing nightly {existing[:7]}",
        }

    return {
        "should_publish": False,
        "reason": f"cannot confirm {current[:7]} is newer than nightly {existing[:7]}; refusing to overwrite",
    }


def verify_checksums(directory: Path, required_files: list[str] | None = None) -> list[str]:
    sums_path = directory / "SHA256SUMS"
    if not sums_path.is_file():
        raise ReleaseCheckError(f"SHA256SUMS not found in {directory}")

    base_dir = directory.resolve()
    seen: dict[str, str] = {}
    for raw_line in sums_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line:
            continue
        match = SHA256_LINE_RE.match(line)
        if not match:
            raise ReleaseCheckError(f"invalid SHA256SUMS line: {raw_line!r}")
        expected_hash, name = match.group(1).lower(), match.group(2)
        if "/" in name or "\\" in name or ".." in name or ":" in name:
            raise ReleaseCheckError(f"unsafe filename in SHA256SUMS: {name!r}")
        if name in seen:
            raise ReleaseCheckError(f"duplicate filename in SHA256SUMS: {name!r}")
        target = directory / name
        if target.is_symlink():
            raise ReleaseCheckError(f"symlink refused in SHA256SUMS: {name!r}")
        if not target.is_file():
            raise ReleaseCheckError(f"missing file listed in SHA256SUMS: {name}")
        if target.resolve().parent != base_dir:
            raise ReleaseCheckError(f"file resolves outside target directory: {name!r}")
        digest = hashlib.sha256()
        with target.open("rb") as fh:
            for chunk in iter(lambda: fh.read(65536), b""):
                digest.update(chunk)
        actual_hash = digest.hexdigest().lower()
        if actual_hash != expected_hash:
            raise ReleaseCheckError(
                f"checksum mismatch for {name}: expected {expected_hash}, got {actual_hash}"
            )
        seen[name] = actual_hash

    if not seen:
        raise ReleaseCheckError("SHA256SUMS contains no entries")

    for req in required_files or []:
        if req not in seen:
            raise ReleaseCheckError(f"required file missing from SHA256SUMS: {req}")

    return sorted(seen.keys())


def format_defender_summary(report_path: Path) -> list[str]:
    data = json.loads(report_path.read_text(encoding="utf-8"))
    files = data.get("files") or []
    all_passed = bool(data.get("all_passed"))
    lines = [
        "### Microsoft Defender Scan",
        "",
        f"- **Result:** {'Passed (exit code 0 for all files)' if all_passed else 'FAILED'}",
        f"- **Scanned at (UTC):** `{data.get('scanned_at_utc', 'unknown')}`",
        f"- **Engine version:** `{data.get('engine_version', 'unavailable')}`",
        f"- **Signature version:** `{data.get('signature_version', 'unavailable')}`",
        f"- **Signature update:** `{data.get('signature_update_status', 'unknown')}`",
        "",
        "| File | Size (bytes) | SHA-256 | Exit code | Result |",
        "| :--- | ---: | :--- | ---: | :--- |",
    ]
    for entry in files:
        status = "Passed" if entry.get("passed") else "FAILED"
        lines.append(
            f"| `{entry.get('file', '')}` | {entry.get('size_bytes', 0)} | "
            f"`{entry.get('sha256', '')}` | {entry.get('exit_code', -1)} | {status} |"
        )
    lines.append("")
    return lines


def collect_git_changes(repo: Path, since_ref: str, to_ref: str) -> list[str]:
    since = since_ref.strip()
    to = to_ref.strip()
    if since.startswith("-"):
        raise ReleaseCheckError(f"invalid --since-ref starting with '-': {since!r}")
    if to.startswith("-"):
        raise ReleaseCheckError(f"invalid --to-ref starting with '-': {to!r}")
    if since:
        rev_range = f"{since}..{to}"
        args = ["git", "-C", str(repo), "log", rev_range, "--no-merges", "--pretty=format:- %s (%h)", "-n", "100"]
    else:
        args = ["git", "-C", str(repo), "log", to, "--no-merges", "--pretty=format:- %s (%h)", "-n", "30"]
    proc = subprocess.run(args, check=False, capture_output=True, text=True, encoding="utf-8")
    if proc.returncode != 0:
        return []
    return [line.strip() for line in proc.stdout.splitlines() if line.strip()]


def build_release_notes(
    *,
    channel: str,
    version: str,
    commit_sha: str,
    build_date: str,
    signed: bool,
    defender_report: Path | None,
    changes: list[str],
    since_ref: str = "",
    macos_signed: bool | None = None,
) -> str:
    short_sha = commit_sha[:7] if commit_sha else "unknown"
    lines: list[str] = []

    if channel == "nightly":
        lines.extend(
            [
                f"<!-- zeal-nightly-sha: {commit_sha} -->",
                f"## Zeal Nightly (`{version}` / `{short_sha}`)",
                "",
                f"- **Built from commit:** `{commit_sha}` ({build_date})",
                "- **Channel:** Rolling nightly prerelease — built automatically after CI succeeds on `main`.",
                "- **Updater note:** Nightly builds are **not** marked as Latest, carry no `release.json` / `release.json.sig`, and are **not** served by `zeal update`.",
                "- **Windows code signing:** Not Authenticode-signed (Windows SmartScreen may warn; verify `SHA256SUMS` before running).",
                "",
            ]
        )
    else:
        lines.extend(
            [
                f"<!-- zeal-stable-sha: {commit_sha} -->",
                f"## Zeal {version}",
                "",
                f"- **Commit:** `{commit_sha}` ({build_date})",
            ]
        )
        if signed:
            lines.append("- **Windows code signing:** Authenticode-signed.")
        else:
            lines.append(
                "- **Windows code signing:** **Unsigned** (no Authenticode certificate configured; Windows SmartScreen may warn — verify `SHA256SUMS` before running)."
            )
        if macos_signed is not None:
            if macos_signed:
                lines.append("- **macOS code signing:** Developer ID signed and notarized.")
            else:
                lines.append("- **macOS code signing:** **Unsigned / unnotarized** (Gatekeeper may warn).")
        lines.extend(
            [
                "- **Signed update manifest:** `release.json` + `release.json.sig` (Ed25519) verified during workflow execution.",
                "",
            ]
        )

    if defender_report and defender_report.is_file():
        lines.extend(format_defender_summary(defender_report))
    elif channel == "stable":
        lines.extend(
            [
                "### Microsoft Defender Scan",
                "",
                "- Scan both final executables with Microsoft Defender and attach results before publishing.",
                "",
            ]
        )

    lines.append("### Changes")
    lines.append("")
    if since_ref:
        lines.append(f"Changes since `{since_ref}`:")
        lines.append("")
    if changes:
        lines.extend(changes)
    else:
        lines.append("- No commit summary available.")
    lines.append("")
    return "\n".join(lines)


def write_github_output(path: Path | None, values: dict[str, object]) -> None:
    if path is None:
        return
    with path.open("a", encoding="utf-8", newline="\n") as fh:
        for key, value in values.items():
            if isinstance(value, bool):
                encoded = "true" if value else "false"
            else:
                encoded = str(value).replace("\r", " ").replace("\n", " ")
            fh.write(f"{key}={encoded}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_inspect = sub.add_parser("inspect", help="Inspect workspace version and release eligibility")
    p_inspect.add_argument("--cargo-toml", type=Path, default=Path("Cargo.toml"))
    p_inspect.add_argument("--cargo-lock", type=Path, default=Path("Cargo.lock"))
    p_inspect.add_argument("--event-mode", choices=["ci_main", "tag_push", "manual"], default="ci_main")
    p_inspect.add_argument("--current-sha", default="")
    p_inspect.add_argument("--expected-tag", default="")
    p_inspect.add_argument("--latest-stable-tag", default="")
    p_inspect.add_argument("--existing-tag-sha", default="")
    p_inspect.add_argument("--existing-release-draft", default="false")
    p_inspect.add_argument("--existing-release-published", default="false")
    p_inspect.add_argument("--github-output", type=Path)

    p_recency = sub.add_parser("check-nightly-recency", help="Prevent older commits from overwriting nightly")
    p_recency.add_argument("--current-sha", required=True)
    p_recency.add_argument("--existing-sha", default="")
    p_recency.add_argument("--compare-status", default="")
    p_recency.add_argument("--repo", type=Path, default=Path("."))
    p_recency.add_argument("--github-output", type=Path)

    p_sums = sub.add_parser("verify-sums", help="Verify SHA256SUMS in a directory")
    p_sums.add_argument("--dir", type=Path, required=True)
    p_sums.add_argument("--require", action="append", default=[])

    p_notes = sub.add_parser("release-notes", help="Generate Markdown release notes")
    p_notes.add_argument("--channel", choices=["stable", "nightly"], required=True)
    p_notes.add_argument("--version", required=True)
    p_notes.add_argument("--commit", required=True)
    p_notes.add_argument("--build-date", required=True)
    p_notes.add_argument("--signed", default="false")
    p_notes.add_argument("--macos-signed", default=None)
    p_notes.add_argument("--defender-report", type=Path)
    p_notes.add_argument("--since-ref", default="")
    p_notes.add_argument("--to-ref", default="HEAD")
    p_notes.add_argument("--repo", type=Path, default=Path("."))
    p_notes.add_argument("--output", type=Path, required=True)

    args = parser.parse_args(argv)
    try:
        if args.command == "inspect":
            result = inspect_release(
                cargo_toml=args.cargo_toml,
                cargo_lock=args.cargo_lock,
                event_mode=args.event_mode,
                current_sha=args.current_sha,
                expected_tag=args.expected_tag,
                latest_stable_tag=args.latest_stable_tag,
                existing_tag_sha=args.existing_tag_sha,
                existing_release_draft=parse_bool(args.existing_release_draft),
                existing_release_published=parse_bool(args.existing_release_published),
            )
            write_github_output(args.github_output, result)
            print(json.dumps(result, indent=2))
        elif args.command == "check-nightly-recency":
            result = check_nightly_recency(
                current_sha=args.current_sha,
                existing_sha=args.existing_sha,
                compare_status=args.compare_status,
                repo=args.repo,
            )
            write_github_output(args.github_output, result)
            print(json.dumps(result, indent=2))
        elif args.command == "verify-sums":
            verified = verify_checksums(args.dir, args.require)
            print(json.dumps({"verified": verified}, indent=2))
        elif args.command == "release-notes":
            changes = collect_git_changes(args.repo, args.since_ref, args.to_ref)
            macos_signed = (
                None if args.macos_signed is None else parse_bool(args.macos_signed)
            )
            notes = build_release_notes(
                channel=args.channel,
                version=args.version,
                commit_sha=args.commit,
                build_date=args.build_date,
                signed=parse_bool(args.signed),
                defender_report=args.defender_report,
                changes=changes,
                since_ref=args.since_ref,
                macos_signed=macos_signed,
            )
            args.output.write_text(notes, encoding="utf-8", newline="\n")
    except ReleaseCheckError as exc:
        print(f"check-release.py: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
