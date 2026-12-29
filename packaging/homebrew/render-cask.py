#!/usr/bin/env python3
"""Render packaging/homebrew/Casks/zeal.rb from template (stdlib only)."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

DEFAULT_TEMPLATE = Path(__file__).resolve().parent / "Casks" / "zeal.rb.template"
DEFAULT_OUTPUT = Path(__file__).resolve().parent / "Casks" / "zeal.rb"

# Strict stable semver only: prerelease and build metadata are rejected.
STABLE_SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
ALLOWED_URL_PREFIX = "https://github.com/P541M/zeal/releases/download/"


class CaskRenderError(ValueError):
    """Raised when cask inputs fail validation."""


def validate_version(raw: str) -> str:
    version = raw.strip()
    if version.startswith("v"):
        raise CaskRenderError(f"version must not include leading 'v': {raw!r}")
    if "-" in version or "+" in version:
        raise CaskRenderError(f"prerelease or build-metadata versions are not allowed in stable cask: {raw!r}")
    if not STABLE_SEMVER_RE.match(version):
        raise CaskRenderError(f"invalid stable semver version: {raw!r}")
    return version


def validate_sha256(raw: str) -> str:
    digest = raw.strip()
    if not SHA256_RE.match(digest):
        raise CaskRenderError(f"sha256 must be exactly 64 hex characters: {raw!r}")
    return digest.lower()


URL_ASSET_RE = re.compile(r"^[A-Za-z0-9._~-]+\.dmg$")


def validate_url(url: str, version: str) -> str:
    cleaned = url.strip()
    if any(ch in cleaned for ch in ('"', "\\", "#")) or any(ord(ch) < 33 or ord(ch) == 127 for ch in cleaned):
        raise CaskRenderError(f"release URL contains disallowed characters: {cleaned!r}")
    expected_prefix = f"{ALLOWED_URL_PREFIX}v{version}/"
    if not cleaned.startswith(expected_prefix):
        raise CaskRenderError(
            f"release URL must start with {expected_prefix!r}: {cleaned!r}"
        )
    asset = cleaned[len(expected_prefix):]
    if not URL_ASSET_RE.match(asset) or ".." in asset:
        raise CaskRenderError(f"release URL asset name is invalid: {asset!r}")
    return cleaned


def render_cask(
    version: str,
    sha256: str,
    *,
    template_path: Path = DEFAULT_TEMPLATE,
    url: str | None = None,
) -> str:
    clean_version = validate_version(version)
    clean_sha256 = validate_sha256(sha256)
    template = template_path.read_text(encoding="utf-8")

    rendered = template.replace("@VERSION@", clean_version).replace("@SHA256@", clean_sha256)
    if url is not None:
        clean_url = validate_url(url, clean_version)
        rendered = re.sub(
            r'url "https://github\.com/P541M/zeal/releases/download/v#\{version\}/Zeal-#\{version\}-aarch64-apple-darwin\.dmg"',
            lambda _: f'url "{clean_url}"',
            rendered,
            count=1,
        )
        if clean_url not in rendered:
            raise CaskRenderError("failed to substitute custom URL into template")

    if "@VERSION@" in rendered or "@SHA256@" in rendered:
        raise CaskRenderError("unsubstituted placeholders remain in rendered cask")
    return rendered


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Render Homebrew cask for Zeal")
    parser.add_argument("--version", required=True, help="Stable semver version (e.g. 0.2.0)")
    parser.add_argument("--sha256", required=True, help="64-hex SHA-256 checksum of the DMG")
    parser.add_argument("--url", help="Optional override URL (must match GitHub stable release path)")
    parser.add_argument("--template", type=Path, default=DEFAULT_TEMPLATE)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    args = parser.parse_args(argv)

    try:
        rendered = render_cask(
            args.version,
            args.sha256,
            template_path=args.template,
            url=args.url,
        )
    except CaskRenderError as exc:
        print(f"render-cask.py: error: {exc}", file=sys.stderr)
        return 1

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(rendered, encoding="utf-8", newline="\n")
    print(f"Wrote {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
