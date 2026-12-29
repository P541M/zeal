#!/usr/bin/env python3
"""Render Winget manifests for P541M.Zeal from templates (stdlib only)."""

from __future__ import annotations

import argparse
import datetime as dt
import re
import sys
from pathlib import Path

PACKAGE_ID = "P541M.Zeal"
DEFAULT_TEMPLATE_DIR = Path(__file__).resolve().parent
TEMPLATE_FILES = (
    "P541M.Zeal.yaml.template",
    "P541M.Zeal.installer.yaml.template",
    "P541M.Zeal.locale.en-US.yaml.template",
)

STABLE_SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
SHA256_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})  (.+)$")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


class ManifestError(ValueError):
    """Raised when Winget manifest input validation fails."""


def normalize_version(raw: str) -> str:
    text = raw.strip()
    if text.startswith("v"):
        text = text[1:]
    if not STABLE_SEMVER_RE.match(text):
        raise ManifestError(
            f"invalid or prerelease version {raw!r}; Winget accepts stable x.y.z versions only"
        )
    return text


def normalize_sha256(raw: str) -> str:
    text = raw.strip()
    if not SHA256_RE.match(text):
        raise ManifestError(f"invalid SHA-256 digest {raw!r}; expected 64 hex characters")
    return text.upper()


def normalize_release_date(raw: str) -> str:
    text = raw.strip()
    if not DATE_RE.match(text):
        raise ManifestError(f"invalid release date {raw!r}; expected YYYY-MM-DD")
    try:
        dt.date.fromisoformat(text)
    except ValueError as exc:
        raise ManifestError(f"invalid calendar release date {raw!r}") from exc
    return text


def validate_installer_url(url: str, version: str) -> str:
    text = url.strip()
    expected_prefix = f"https://github.com/P541M/zeal/releases/download/v{version}/"
    if any(ch.isspace() for ch in text):
        raise ManifestError(f"installer URL must not contain whitespace: {url!r}")
    if not text.startswith(expected_prefix):
        raise ManifestError(
            f"installer URL must start with {expected_prefix!r}: {url!r}"
        )
    remainder = text[len(expected_prefix) :]
    if not remainder or "/" in remainder or "\\" in remainder or ".." in remainder:
        raise ManifestError(f"installer URL asset name is invalid: {url!r}")
    return text


def default_installer_url(version: str) -> str:
    return f"https://github.com/P541M/zeal/releases/download/v{version}/zeal-{version}-setup.exe"


def read_sha256_from_sums(sums_path: Path, filename: str) -> str:
    if not sums_path.is_file():
        raise ManifestError(f"SHA256SUMS file not found: {sums_path}")
    seen: dict[str, str] = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        match = SHA256_LINE_RE.match(stripped)
        if not match:
            raise ManifestError(f"malformed line in {sums_path}: {line!r}")
        digest, entry = match.groups()
        key = entry.casefold()
        if key in seen:
            raise ManifestError(f"duplicate entry {entry!r} in {sums_path}")
        seen[key] = normalize_sha256(digest)
    target = filename.casefold()
    if target not in seen:
        raise ManifestError(f"entry {filename!r} not found in {sums_path}")
    return seen[target]


def render_manifests(
    *,
    version: str,
    sha256: str,
    release_date: str,
    output_dir: Path,
    installer_url: str | None = None,
    template_dir: Path = DEFAULT_TEMPLATE_DIR,
) -> list[Path]:
    clean_version = normalize_version(version)
    clean_sha256 = normalize_sha256(sha256)
    clean_date = normalize_release_date(release_date)
    clean_url = validate_installer_url(
        default_installer_url(clean_version) if installer_url is None else installer_url,
        clean_version,
    )

    replacements = {
        "{{VERSION}}": clean_version,
        "{{RELEASE_DATE}}": clean_date,
        "{{INSTALLER_URL}}": clean_url,
        "{{INSTALLER_SHA256}}": clean_sha256,
    }

    output_dir.mkdir(parents=True, exist_ok=True)
    written: list[Path] = []
    for template_name in TEMPLATE_FILES:
        template_path = template_dir / template_name
        if not template_path.is_file():
            raise ManifestError(f"template not found: {template_path}")
        content = template_path.read_text(encoding="utf-8")
        for token, value in replacements.items():
            content = content.replace(token, value)
        if "{{" in content or "}}" in content:
            raise ManifestError(f"unresolved placeholder left in rendered {template_name}")
        out_name = template_name.removesuffix(".template")
        out_path = output_dir / out_name
        out_path.write_text(content, encoding="utf-8", newline="\n")
        written.append(out_path)
    return written


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="Stable semver version (x.y.z)")
    sha_group = parser.add_mutually_exclusive_group(required=True)
    sha_group.add_argument("--sha256", help="Installer SHA-256 hex digest (64 hex chars)")
    sha_group.add_argument("--sha256sums", type=Path, help="Path to SHA256SUMS file")
    parser.add_argument("--release-date", required=True, help="Release date (YYYY-MM-DD)")
    parser.add_argument(
        "--installer-url",
        help="Override installer URL (defaults to GitHub Releases setup.exe asset)",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        required=True,
        help="Directory where rendered YAML manifests will be written",
    )
    parser.add_argument(
        "--template-dir",
        type=Path,
        default=DEFAULT_TEMPLATE_DIR,
        help=argparse.SUPPRESS,
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        version = normalize_version(args.version)
        if args.sha256 is not None:
            sha256 = args.sha256
        else:
            expected_file = f"zeal-{version}-setup.exe"
            sha256 = read_sha256_from_sums(args.sha256sums, expected_file)
        written = render_manifests(
            version=version,
            sha256=sha256,
            release_date=args.release_date,
            installer_url=args.installer_url,
            output_dir=args.output_dir,
            template_dir=args.template_dir,
        )
    except ManifestError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    for path in written:
        print(path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
