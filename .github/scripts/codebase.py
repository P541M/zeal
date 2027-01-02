"""Regenerate or verify CODEBASE.md from Git index paths and working files. Python 3.11+."""
import argparse
import re
import subprocess
import tomllib
from collections import defaultdict
from pathlib import Path

DOC = Path("CODEBASE.md")
MARK = "<!-- generated reference -->"


def check(body, paths):
    ids = re.findall(r"^## \[([\w-]+)\]", body, re.M)
    links = set(re.findall(r"\]\(#([\w-]+)\)", body))
    anchors = re.findall(r'<a id="([\w-]+)"></a>', body)
    if len(ids) != len(set(ids)) or len(anchors) != len(set(anchors)):
        raise SystemExit("Duplicate section ID or anchor")
    if links - set(anchors):
        raise SystemExit(f"Unresolved links: {links - set(anchors)}")
    for path in re.findall(r"\]\(([^)#]+)\)", body.split(MARK)[0]):
        if "://" not in path and path not in paths:
            raise SystemExit(f"Missing linked file: {path}")
    if not {"START", "ROUTES", "MAINTAIN", "COMMANDS", "EVENTS", "FILES"} <= set(ids):
        raise SystemExit("Missing required section")
    routes = body.split("## [ROUTES]")[1].split("\n## ")[0]
    for section in ("COMMANDS", "EVENTS"):
        registry = body.split(f"## [{section}]")[1].split("\n## ")[0]
        variants = re.findall(r"^\| `(\w+)`", registry, re.M)
        missing = [v for v in variants if f"`{v}`" not in routes]
        if not variants or missing:
            raise SystemExit(f"Check {section} coverage in ROUTES: {missing}")
    inventory = re.findall(r"^\| `([^`]+)` \|", body.split("## [FILES]")[-1], re.M)
    if sorted(inventory) != sorted(paths):
        raise SystemExit("Inventory differs from tracked files")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    paths = subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0")[:-1]
    if not DOC.exists() or MARK not in DOC.read_text("utf8"):
        raise SystemExit("Missing CODEBASE.md or generated reference marker")
    original = DOC.read_text("utf8")
    if original.count(MARK) != 1:
        raise SystemExit("Expected one generated reference marker")
    body = original.split(MARK)[0] + MARK + "\n\n" + reference(paths)
    check(body, paths)
    if args.write:
        DOC.write_text(body, encoding="utf8", newline="\n")
    elif body != original:
        raise SystemExit("Stale CODEBASE.md. Run python .github/scripts/codebase.py --write")
    print(f"Verified {len(paths)} paths")


def short(path):
    return path.removeprefix("crates/zeal-").replace("/src/", "/").removesuffix(".rs")


def names(items):
    return ", ".join(f"`{x}`" for x in sorted(set(items))) or "—"


def table(out, title, columns):
    if title.startswith("## ["):
        out.extend(["", f'<a id="{title.split("[")[1].split("]")[0].lower()}"></a>'])
    out.extend(["", title, "", "| " + " | ".join(columns) + " |",
                "|" + "---|" * len(columns)])


def row(out, *cells):
    out.append("| " + " | ".join(c.replace("|", r"\|") for c in cells) + " |")


def reference(paths):
    rust = {p: Path(p).read_text("utf8") for p in paths if p.endswith(".rs")}
    src = {p: s.split("\n#[cfg(test)]\nmod tests")[0] for p, s in rust.items() if "/src/" in p}
    manifests = {p.split("/")[1]: tomllib.loads(Path(p).read_text("utf8"))
                 for p in paths if p.startswith("crates/") and p.endswith("/Cargo.toml")}
    members = tomllib.loads(Path("Cargo.toml").read_text("utf8"))["workspace"]["members"]
    if sorted(members) != sorted("crates/" + k for k in manifests):
        raise SystemExit("Check Cargo workspace membership against the atlas")
    out = ['<a id="deps"></a>', "", "## [DEPS] Manifest edges", "",
           "Union across target platforms. Dev edges include test and benchmark dependencies. "
           "Look up features and version pins in the named manifest, workspace defaults in Cargo.toml."]
    deps = defaultdict(set)
    for crate, data in manifests.items():
        for target in [data, *data.get("target", {}).values()]:
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                deps[crate, kind].update(target.get(kind, {}))
    table(out, "### Direct dependencies", ["Crate", "Zeal", "Used by (normal)", "External", "Dev / build"])
    for crate in manifests:
        normal = deps[crate, "dependencies"]
        row(out, names([crate]), names(normal & manifests.keys()),
            names(k for k in manifests if crate in deps[k, "dependencies"]),
            names(normal - manifests.keys()), names(deps[crate, "dev-dependencies"] | deps[crate, "build-dependencies"]))

    protocol = src["crates/zeal-protocol/src/lib.rs"]
    references = defaultdict(set)
    cases = defaultdict(set)
    accesses = defaultdict(set)
    for p, text in rust.items():
        production = src.get(p, "")
        function = ""
        for match in re.finditer(r"(?m)\b(ClientCommand|ServerEvent)::(\w+)|^[ \t]*(?:pub(?:\([^)]*\))? )?(?:async )?fn (\w+)", text):
            if match[3]:
                function = match[3]
                continue
            index = references if match.start() < len(production) else cases
            site = short(p)
            if index is references and function:
                site += "::" + function
            index[match[1], match[2]].add(site)
        if p != "crates/zeal-core/src/config.rs":
            for field in re.findall(r"\.(\w+)", production):
                accesses[field].add(short(p))
    gates = protocol.split("pub fn is_privileged(&self) -> bool {")
    privileged = {
        "ClientCommand": set(re.findall(r"Self::(\w+)", gates[1].split("\n    }")[0])),
        "ServerEvent": set(re.findall(r"Self::(\w+)", gates[2].split("=> true")[0])),
    }
    for enum, label in [("ClientCommand", "COMMANDS"), ("ServerEvent", "EVENTS")]:
        table(out, f"## [{label}] {enum} references", ["Variant", "Privileged", "Payload fields", "Source sites", "Test / bench sites"])
        block = protocol.split(f"pub enum {enum} {{\n")[1].split("\n}")[0]
        block = re.sub(r"//[^\n]*", "", block)
        for part in re.split(r"(?m)^    (?=[A-Z])", block)[1:]:
            key = re.match(r"\w+", part)[0]
            row(out, names([key]), "yes" if key in privileged[enum] else "no",
                names(re.findall(r"\b(\w+): ", part)),
                names(references[enum, key]), names(cases[enum, key]))
    config = src["crates/zeal-core/src/config.rs"]
    table(out, "## [CONFIG] Configuration fields", ["Section / type", "Field", "Rust type", "Default expression or source", "Member access outside config.rs"])
    structs = dict(re.findall(r"pub struct (\w+) \{\n(.*?)\n}", config, re.S))
    defaults = dict(re.findall(r"impl Default for (\w+) \{(.*?)\n}", config, re.S))
    for section, typ in re.findall(r"pub (\w+): (.*),", structs["ZealConfig"]):
        key = "PluginSettings" if section == "plugins" else typ
        for field, kind in re.findall(r"pub (\w+): (.*),", structs[key]):
            default = re.search(rf"(?m)^ +{field}: (.+),$", defaults.get(key, ""))
            row(out, f"`{section}` / {key}", names([field]), names([kind]),
                names([default[1]]) if default else f"see {key}",
                names(accesses[field]))
    store = src["crates/zeal-core/src/store.rs"]
    table(out, "## [SQL] EventStore SQL sites", ["Table", "DDL and ensure_column fields", "Read sites", "Mutation / migration sites"])
    functions = {}
    for p, text in src.items():
        if "zeal-core/" in p:
            for f in re.split(r"(?m)^[ \t]*(?:pub(?:\(crate\))? )?(?:async )?fn ", text)[1:]:
                functions[Path(p).stem + "::" + f.split("(")[0]] = f
    ddl_pattern = r"CREATE (?:VIRTUAL )?TABLE IF NOT EXISTS (\w+)(?: USING fts5)?\s*\((.*?)\n\s*\)"
    for key, ddl in re.findall(ddl_pattern, store, re.S):
        def sites(verb):
            pattern = re.compile(rf"\b(?:{verb})\s+{key}\b", re.I)
            return names(k for k, f in functions.items() if pattern.search(f))
        columns = re.findall(r"(?m)^\s+([a-z_]\w*)(?:\s+|,)", ddl)
        columns += re.findall(rf'ensure_column\(\s*&tx,\s*"{key}",\s*"(\w+)"', store)
        row(out, names([key]), names(columns), sites("FROM|JOIN"), sites("INTO|UPDATE|DELETE FROM|ALTER TABLE|IF NOT EXISTS"))
    env = defaultdict(set)
    for p, s in src.items():
        for key in re.findall(r'"((?:ZEAL_|[A-Z]+_API_KEY|PATH|COMSPEC|SHELL|HOSTNAME|COMPUTERNAME|TMPDIR|USERPROFILE|HOME|LOCALAPPDATA|PROGRAMFILES)[A-Z_0-9]*)"', s):
            env[key].add(short(p))
    table(out, "## [ENV] Literal environment names and prefixes", ["Name", "Definition / use / scrubbing"])
    for key in sorted(env):
        row(out, names([key]), names(env[key]))
    table(out, "## [MODULES] Rust import paths and local definitions",
          ["File", "Explicit project use paths", "Local functions and types", "Inline test cases"])
    for p, text in rust.items():
        imports = re.findall(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))? )?use ((?:crate|super|self|zeal_\w+)::[^;]+);", text)
        imports = [" ".join(i.split()) for i in imports]
        local = re.findall(r"(?m)^[ \t]*(?:async |unsafe |const )*(?:fn|struct|enum|trait|type) (\w+)", src.get(p, text))
        cases = test_names(text) if p in src else []
        if imports or local or cases:
            row(out, names([short(p)]), names(imports), names(local), names(cases))
    inventory(out, paths, rust, src)
    return "\n".join(out) + "\n"


ROLES = {
    "assets/brand/zeal-icon-512.png": "App icon raster installed by the Linux packages",
    "assets/brand/zeal-icon-small.svg": "App icon variant for 32 px and below",
    "assets/brand/zeal-icon.svg": "App icon source: white mark on a violet tile",
    "assets/brand/zeal-mark-light.svg": "Light mark for dark backgrounds",
    "assets/brand/zeal-mark.svg": "Dark mark, the logo source embedded by the desktop app",
    "assets/brand/zeal.icns": "macOS app bundle icon",
    "assets/brand/zeal.ico": "Windows executable and installer icon",
    "cli/zeal.rc": "Windows resource that embeds the icon in zeal.exe",
    ".claude/rules/zeal.md": "Claude Code orientation rule",
    ".github/ISSUE_TEMPLATE/bug_report.yml": "Structured GitHub issue form for bug reports",
    ".github/ISSUE_TEMPLATE/config.yml": "Issue chooser config directing security reports to private advisories",
    ".github/ISSUE_TEMPLATE/feature_request.yml": "Structured GitHub issue form for feature requests",
    ".github/scripts/codebase.py": "Build and check this reference in the CI changes job",
    ".github/scripts/test-workspace.ps1": "Run grouped Cargo tests for the Windows CI matrix",
    ".github/workflows/ci.yml": "Classify changes, check atlas, lint, run test groups and gate merges",
    ".github/workflows/release.yml": "Build artifacts, verify tag, sign and create draft release",
    ".github/copilot-instructions.md": "Copilot project orientation",
    ".cursor/rules/zeal.mdc": "Cursor project orientation",
    ".gitignore": "Local state and build exclusions",
    "AGENTS.md": "Engineering contract and required context",
    "CODEBASE.md": "Orientation, execution traces and generated atlas",
    "CONTRIBUTING.md": "Contributor setup, verification commands and pull request expectations",
    "Cargo.lock": "Workspace dependency resolution",
    "Cargo.toml": "Workspace members, package defaults, versions and profiles",
    "LICENSE-APACHE": "Apache 2.0 terms",
    "LICENSE-MIT": "MIT terms",
    "README.md": "User introduction and setup",
    "packaging/windows/build.ps1": "Stage Windows package and invoke Inno Setup",
    "packaging/windows/zeal.iss": "Windows installer recipe",
    "browser/tests/support/mod": "Expose the fake CDP test server",
    "core/tests/engine_turns/main": "Compile the four turn suites as one integration target",
    "gui/views/settings/browser": "Browser origin controls and browser preferences",
    "gui/views/settings/general": "General settings form",
    "gui/views/settings/keybindings": "Shortcut and preset controls",
    "gui/views/settings/permissions": "Permission policy controls",
    "cli/main": "Parse flags, choose runtime, attach sessions and dispatch commands",
    "core/acl": "Owner-only files, platform permissions and replacement",
    "core/config": "Typed defaults, config loading and live snapshots",
    "core/engine": "Command dispatch, session writes, turn execution and broadcast",
    "core/paths": "Resolve configuration and state locations",
    "core/store": "SQLite schema, migration and record access",
    "core/transport": "In-process command and event transport",
}


def test_names(text):
    return re.findall(r"#\[(?:\w+::)?test(?:\(.*?\))?\]\s*(?:#\[.*?\]\s*)*(?:async )?fn (\w+)", text)


def inventory(out, paths, rust, src):
    symbols = defaultdict(set)
    uses = defaultdict(set)
    for p, s in rust.items():
        for word in set(re.findall(r"\b\w+\b", s)):
            uses[word].add(p)
        symbols[p].update(re.findall(
            r"(?m)^\s*pub(?:\([^)]*\))? (?:async |unsafe |const )?(?:fn|enum|struct|trait|type|const|static) (\w+)",
            src.get(p, s)))
    out.extend(["", '<a id="files"></a>', "", "## [FILES] Tracked file inventory", "",
                "Paths are exact. Rust source rows list visible declarations and candidate consumers "
                "of distinctive names. Test rows list test functions and source candidates. "
                "Grouped test modules compile via their parent. Read the enclosing module for private helpers."])
    last = None
    for p in paths:
        group = p.split("/")[1] if p.startswith("crates/") else "docs" if p.startswith("docs/") else "packaging" if p.startswith("packaging/") else "Root and automation"
        if group != last:
            table(out, f"### {group}", ["Path", "Responsibility", "Symbols / cases", "Related files"])
            last = group
        key = short(p)
        file = Path(p)
        role = ROLES.get(key, file.stem.replace("_", " "))
        related = set()
        if p in rust:
            s = rust[p]
            intro = re.match(r"(?://!.*\n)+", s)
            if intro:
                paragraph = intro[0].split("//!\n")[0].replace("//!", "").split()
                role = " ".join(paragraph).split(". ")[0].rstrip(".") or role
            if p in src:
                for name in symbols[p]:
                    if len(name) >= 5 and len(uses[name]) <= 24:
                        related.update(uses[name] - {p})
                for module in re.findall(r"(?m)^(?:pub(?:\(.+?\))? )?mod (\w+);", s):
                    base = file.parent if file.stem in ("mod", "lib", "main") else file.with_suffix("")
                    related.update(x for x in [(base / (module + ".rs")).as_posix(),
                                               (base / module / "mod.rs").as_posix()] if x in rust)
            else:
                symbols[p].update(test_names(s))
                for module in re.findall(r"(?m)^(?:pub )?mod (\w+);", s):
                    related.update(k for k in rust if k == (file.parent / (module + ".rs")).as_posix())
                if not intro and key not in ROLES:
                    role = ("Test support for " if "/support/" in p else "Exercise ") + role
                for owner in src:
                    if any(p in uses[n] and len(n) >= 5 and len(uses[n]) <= 24 for n in symbols[owner]):
                        related.add(owner)
        elif p.endswith("/Cargo.toml"):
            role = f"Package and target declarations for {file.parent.name}"
            related.add("Cargo.toml")
        elif p.endswith(".png"):
            role = "Documentation screenshot"
        elif p.startswith("docs/"):
            role = file.read_text("utf8").splitlines()[0].lstrip("# ")
        elif p.endswith(".ttf"):
            role = "Bundled font face"
            related.add("crates/zeal-gui/src/fonts.rs")
        elif "/fixtures/" in p or "/presets/" in p:
            role = ("Plugin manifest" if "/presets/" in p else "Recorded input") + " · " + role
            related.update(k for k, s in rust.items() if file.name in s)
        row(out, names([p]), role, names(symbols[p]), names(short(x) for x in related))


if __name__ == "__main__":
    main()
