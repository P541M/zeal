#!/usr/bin/env python3
"""Render a Scoop manifest (zeal.json) from packaging/scoop/zeal.json.template (stdlib only)."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

DEFAULT_TEMPLATE = Path(__file__).resolve().parent / "zeal.json.template"
STABLE_SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
SHA256_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})  (.+)$")


class ScoopManifestError(ValueError):
    """Raised when Scoop manifest input validation fails."""


def normalize_version(raw: str) -> str:
    text = raw.strip()
    if text.startswith("v"):
        text = text[1:]
    if not STABLE_SEMVER_RE.match(text):
        raise ScoopManifestError(
            f"invalid or prerelease version {raw!r}; Scoop manifests target stable x.y.z releases only"
        )
    return text


def normalize_sha256(raw: str) -> str:
    text = raw.strip()
    if not SHA256_RE.match(text):
        raise ScoopManifestError(f"invalid SHA-256 digest {raw!r}; expected 64 hex characters")
    return text.lower()


def default_binary_url(version: str) -> str:
    return (
        f"https://github.com/P541M/zeal/releases/download/v{version}/"
        f"zeal-{version}-x86_64-pc-windows-msvc.exe#/zeal.exe"
    )


def validate_binary_url(url: str, version: str) -> str:
    text = url.strip()
    expected_prefix = f"https://github.com/P541M/zeal/releases/download/v{version}/"
    if any(ch.isspace() for ch in text):
        raise ScoopManifestError(f"binary URL must not contain whitespace: {url!r}")
    if not text.startswith(expected_prefix):
        raise ScoopManifestError(
            f"binary URL must start with {expected_prefix!r}: {url!r}"
        )
    remainder = text[len(expected_prefix) :]
    asset, sep, fragment = remainder.partition("#/")
    if not asset or "/" in asset or "\\" in asset or ".." in asset:
        raise ScoopManifestError(f"binary URL asset name is invalid: {url!r}")
    if sep and (not fragment or "/" in fragment or "\\" in fragment or ".." in fragment):
        raise ScoopManifestError(f"binary URL rename fragment is invalid: {url!r}")
    return text


def read_sha256_from_sums(sums_path: Path, filename: str) -> str:
    if not sums_path.is_file():
        raise ScoopManifestError(f"SHA256SUMS file not found: {sums_path}")
    seen: dict[str, str] = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        match = SHA256_LINE_RE.match(stripped)
        if not match:
            raise ScoopManifestError(f"malformed line in {sums_path}: {line!r}")
        digest, entry = match.groups()
        key = entry.casefold()
        if key in seen:
            raise ScoopManifestError(f"duplicate entry {entry!r} in {sums_path}")
        seen[key] = normalize_sha256(digest)
    target = filename.casefold()
    if target not in seen:
        raise ScoopManifestError(f"entry {filename!r} not found in {sums_path}")
    return seen[target]


def render_manifest(
    *,
    version: str,
    sha256: str,
    output_path: Path,
    binary_url: str | None = None,
    template_path: Path = DEFAULT_TEMPLATE,
) -> Path:
    clean_version = normalize_version(version)
    clean_sha256 = normalize_sha256(sha256)
    clean_url = validate_binary_url(
        default_binary_url(clean_version) if binary_url is None else binary_url,
        clean_version,
    )
    if not template_path.is_file():
        raise ScoopManifestError(f"template not found: {template_path}")

    content = template_path.read_text(encoding="utf-8")
    for token, value in (
        ("{{VERSION}}", clean_version),
        ("{{BINARY_URL}}", clean_url),
        ("{{BINARY_SHA256}}", clean_sha256),
    ):
        content = content.replace(token, value)

    if "{{" in content or "}}" in content:
        raise ScoopManifestError("unresolved placeholder left in rendered Scoop manifest")

    parsed = json.loads(content)
    if parsed.get("version") != clean_version:
        raise ScoopManifestError("rendered Scoop manifest version mismatch")

    rendered = json.dumps(parsed, indent=4) + "\n"
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(rendered, encoding="utf-8", newline="\n")
    return output_path


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="Stable semver version (x.y.z)")
    sha_group = parser.add_mutually_exclusive_group(required=True)
    sha_group.add_argument("--sha256", help="Standalone executable SHA-256 hex digest")
    sha_group.add_argument("--sha256sums", type=Path, help="Path to SHA256SUMS file")
    parser.add_argument(
        "--binary-url",
        help="Override binary URL (defaults to GitHub Releases standalone exe with #/zeal.exe)",
    )
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="Destination path for zeal.json",
    )
    parser.add_argument(
        "--template",
        type=Path,
        default=DEFAULT_TEMPLATE,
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
            expected_file = f"zeal-{version}-x86_64-pc-windows-msvc.exe"
            sha256 = read_sha256_from_sums(args.sha256sums, expected_file)
        out = render_manifest(
            version=version,
            sha256=sha256,
            binary_url=args.binary_url,
            output_path=args.output,
            template_path=args.template,
        )
    except (ScoopManifestError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
