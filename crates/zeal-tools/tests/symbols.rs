use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;
use zeal_tools::symbols::{
    AstOutlineArgs, MAX_INDEX_FILE_BYTES, SymbolIndex, SymbolKind, SymbolSearchArgs, ast_outline,
};

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent dir")).expect("create dir");
    fs::write(path, content).expect("write file");
}

fn no_exclude(_rel: &str) -> bool {
    false
}

#[test]
fn extracts_rust_python_and_typescript_symbols() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(
        root,
        "src/lib.rs",
        "\
pub struct Engine {
    id: u32,
}

impl Engine {
    pub fn run(&self) -> u8 {
        1
    }
}

pub fn helper() {}
",
    );

    write_file(
        root,
        "app/worker.py",
        "\
class Worker:
    def execute(self, task):
        return task

def top_fn():
    pass
",
    );

    write_file(
        root,
        "web/app.ts",
        "\
export class Service {
    fetch(id: string): void {}
}

export function standalone(): number {
    return 42;
}

export const arrowFn = (x: number) => x + 1;
",
    );

    let mut index = SymbolIndex::new(root);
    let stats = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(stats.complete);
    assert_eq!(stats.files, 3);

    let rs = ast_outline(
        root,
        &AstOutlineArgs {
            path: "src/lib.rs".to_string(),
        },
        &no_exclude,
    )
    .expect("rust outline");
    let rs_tuples: Vec<_> = rs
        .iter()
        .map(|s| (s.name.as_str(), s.kind, s.line, s.container.as_deref()))
        .collect();
    assert_eq!(
        rs_tuples,
        vec![
            ("Engine", SymbolKind::Struct, 1, None),
            ("run", SymbolKind::Method, 6, Some("Engine")),
            ("helper", SymbolKind::Function, 11, None),
        ]
    );

    let py = ast_outline(
        root,
        &AstOutlineArgs {
            path: "app/worker.py".to_string(),
        },
        &no_exclude,
    )
    .expect("python outline");
    let py_tuples: Vec<_> = py
        .iter()
        .map(|s| (s.name.as_str(), s.kind, s.line, s.container.as_deref()))
        .collect();
    assert_eq!(
        py_tuples,
        vec![
            ("Worker", SymbolKind::Class, 1, None),
            ("execute", SymbolKind::Method, 2, Some("Worker")),
            ("top_fn", SymbolKind::Function, 5, None),
        ]
    );

    let ts = ast_outline(
        root,
        &AstOutlineArgs {
            path: "web/app.ts".to_string(),
        },
        &no_exclude,
    )
    .expect("typescript outline");
    let ts_tuples: Vec<_> = ts
        .iter()
        .map(|s| (s.name.as_str(), s.kind, s.line, s.container.as_deref()))
        .collect();
    assert_eq!(
        ts_tuples,
        vec![
            ("Service", SymbolKind::Class, 1, None),
            ("fetch", SymbolKind::Method, 2, Some("Service")),
            ("standalone", SymbolKind::Function, 5, None),
            ("arrowFn", SymbolKind::Function, 9, None),
        ]
    );
}

#[test]
fn signature_never_contains_a_value_or_a_body() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(
        root,
        "src/lib.rs",
        "\
pub const KEY: &str = \"sk-secret\";
pub fn go(&self) -> u8 { 1 }
",
    );

    let syms = ast_outline(
        root,
        &AstOutlineArgs {
            path: "src/lib.rs".to_string(),
        },
        &no_exclude,
    )
    .expect("outline");

    let key = syms.iter().find(|s| s.name == "KEY").expect("KEY");
    assert_eq!(key.signature, "pub const KEY: &str");
    assert!(!key.signature.contains("sk-secret"));

    let go = syms.iter().find(|s| s.name == "go").expect("go");
    assert_eq!(go.signature, "pub fn go(&self) -> u8");
    assert!(!go.signature.contains('{'));
}

#[test]
fn file_with_a_syntax_error_still_yields_other_symbols() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(root, "src/lib.rs", "pub struct A;\nfn broken( {\n");

    let syms = ast_outline(
        root,
        &AstOutlineArgs {
            path: "src/lib.rs".to_string(),
        },
        &no_exclude,
    )
    .expect("outline");
    assert!(
        syms.iter()
            .any(|s| s.name == "A" && s.kind == SymbolKind::Struct),
        "expected struct A, got {syms:?}"
    );
}

#[test]
fn ignored_protected_and_oversized_files_are_not_indexed() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(root, ".gitignore", "ignored.rs\n");
    write_file(root, ".zealignore", "zignored.rs\n");
    write_file(root, "ignored.rs", "pub fn from_gitignore() {}\n");
    write_file(root, "zignored.rs", "pub fn from_zealignore() {}\n");
    write_file(root, ".zeal/x.rs", "pub fn from_zeal() {}\n");
    write_file(root, ".git/x.rs", "pub fn from_git() {}\n");
    write_file(root, ".env.ts", "export function from_env() {}\n");
    write_file(root, "private/secret.rs", "pub fn from_private() {}\n");

    let mut huge = String::from("pub fn from_huge() {}\n");
    huge.push_str(&"// ".repeat((MAX_INDEX_FILE_BYTES as usize / 3) + 100));
    write_file(root, "src/huge.rs", &huge);

    write_file(root, "src/lib.rs", "pub fn visible() {}\n");

    let exclude = |rel: &str| rel.starts_with("private/");
    let mut index = SymbolIndex::new(root);
    let stats = index.refresh(&exclude, Instant::now() + Duration::from_secs(10));
    assert!(stats.complete);
    assert_eq!(stats.files, 1);

    let hits = index
        .search(
            &SymbolSearchArgs {
                query: "from_".to_string(),
                kind: None,
                path: None,
                max_results: None,
            },
            SystemTime::now(),
        )
        .expect("search");
    assert!(hits.is_empty(), "unexpected hits: {hits:?}");

    let vis = index
        .search(
            &SymbolSearchArgs {
                query: "visible".to_string(),
                kind: None,
                path: None,
                max_results: None,
            },
            SystemTime::now(),
        )
        .expect("search visible");
    assert_eq!(vis.len(), 1);
    assert_eq!(vis[0].path, "src/lib.rs");
}

#[test]
fn links_out_of_the_workspace_are_not_followed() {
    let outside = TempDir::new().expect("outside tempdir");
    write_file(outside.path(), "secret.rs", "pub fn outside_secret() {}\n");

    let ws = TempDir::new().expect("ws tempdir");
    write_file(ws.path(), "src/lib.rs", "pub fn inside() {}\n");

    let link_path = ws.path().join("ext");
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link_path)
            .arg(outside.path())
            .status()
            .expect("mklink /J");
        assert!(status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), &link_path).expect("symlink");
    }

    let mut index = SymbolIndex::new(ws.path());
    let stats = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(stats.complete);
    assert_eq!(stats.files, 1);

    let hits = index
        .search(
            &SymbolSearchArgs {
                query: "outside_secret".to_string(),
                kind: None,
                path: None,
                max_results: None,
            },
            SystemTime::now(),
        )
        .expect("search");
    assert!(hits.is_empty(), "linked file must not be indexed");

    let err = ast_outline(
        ws.path(),
        &AstOutlineArgs {
            path: "ext/secret.rs".to_string(),
        },
        &no_exclude,
    );
    assert!(
        err.is_err(),
        "ast_outline through link outside workspace must fail"
    );
}

#[test]
fn refresh_parses_only_changed_files() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(root, "src/a.rs", "pub fn alpha() {}\n");
    write_file(root, "src/b.rs", "pub fn beta() {}\n");

    let mut index = SymbolIndex::new(root);
    let first = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(first.complete);
    assert_eq!(first.files, 2);
    assert_eq!(first.parsed, 2);

    let second = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(second.complete);
    assert_eq!(second.files, 2);
    assert_eq!(second.parsed, 0);

    write_file(
        root,
        "src/b.rs",
        "pub fn beta() {}\npub fn beta_extra() {}\n",
    );
    let third = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(third.complete);
    assert_eq!(third.files, 2);
    assert_eq!(third.parsed, 1);

    fs::remove_file(root.join("src/b.rs")).expect("remove b.rs");
    let fourth = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(fourth.complete);
    assert_eq!(fourth.files, 1);
    assert_eq!(fourth.parsed, 0);
}

#[test]
fn expired_deadline_returns_a_partial_index() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(root, "src/a.rs", "pub fn alpha() {}\n");
    write_file(root, "src/b.rs", "pub fn beta() {}\n");

    let mut index = SymbolIndex::new(root);
    let partial = index.refresh(&no_exclude, Instant::now());
    assert!(!partial.complete);

    let full = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(full.complete);
    assert_eq!(full.files, 2);
}

#[test]
fn search_prefers_exact_then_prefix_then_popular() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(
        root,
        "src/defs.rs",
        "\
pub fn prerun() {}
pub fn run_rare() {}
pub fn run_all() {}
pub fn run() {}
",
    );
    write_file(root, "src/u1.rs", "pub fn a() { run_all(); }\n");
    write_file(root, "src/u2.rs", "pub fn b() { run_all(); }\n");
    write_file(root, "src/u3.rs", "pub fn c() { run_all(); }\n");

    let mut index = SymbolIndex::new(root);
    let stats = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(stats.complete);

    let hits = index
        .search(
            &SymbolSearchArgs {
                query: "run".to_string(),
                kind: None,
                path: None,
                max_results: None,
            },
            SystemTime::now(),
        )
        .expect("search");
    let names: Vec<_> = hits.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["run", "run_all", "run_rare", "prerun"]);
}

#[test]
fn repo_map_ranks_shared_symbols_and_respects_the_budget() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    write_file(
        root,
        "src/core.rs",
        "\
pub fn popular_symbol() {}
pub fn lonely_symbol() {}
",
    );
    write_file(root, "src/u1.rs", "pub fn f1() { popular_symbol(); }\n");
    write_file(root, "src/u2.rs", "pub fn f2() { popular_symbol(); }\n");
    write_file(root, "src/u3.rs", "pub fn f3() { popular_symbol(); }\n");

    let mut index = SymbolIndex::new(root);
    let stats = index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(stats.complete);

    let now = SystemTime::now();
    // Enough room for header + one symbol line, not two.
    let budget = 55;
    let map1 = index.repo_map(budget, now).expect("non-empty map");
    let map2 = index.repo_map(budget, now).expect("non-empty map");

    assert_eq!(map1, map2);
    assert!(map1.len() <= budget, "map exceeded budget: {map1:?}");
    assert!(
        map1.contains("popular_symbol"),
        "expected popular_symbol in {map1:?}"
    );
    assert!(
        !map1.contains("lonely_symbol"),
        "did not expect lonely_symbol in {map1:?}"
    );
}

#[test]
fn signature_never_contains_a_default_value() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    write_file(
        root,
        "a.py",
        "def connect(host, key=\"sk-secret\", port: int = 5) -> int:\n    pass\n",
    );
    write_file(
        root,
        "b.ts",
        "export function open(key: string = \"sk-secret\", { mode = \"sk-secret\" } = {}): void {}\n",
    );
    let signature = |path: &str| {
        let args = AstOutlineArgs {
            path: path.to_string(),
        };
        ast_outline(root, &args, &no_exclude).expect("outline")[0]
            .signature
            .clone()
    };
    assert_eq!(
        signature("a.py"),
        "def connect(host, key=…, port: int = …) -> int"
    );
    assert_eq!(
        signature("b.ts"),
        "function open(key: string = …, { mode = … } = …): void"
    );
}

#[test]
fn newly_protected_files_leave_the_index_even_without_time() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    write_file(root, "private/x.rs", "pub struct Hidden;\n");
    let mut index = SymbolIndex::new(root);
    index.refresh(&no_exclude, Instant::now() + Duration::from_secs(10));
    assert!(index.repo_map(1_000, SystemTime::now()).is_some());

    let exclude = |rel: &str| rel.starts_with("private/");
    assert!(!index.refresh(&exclude, Instant::now()).complete);
    assert_eq!(index.repo_map(1_000, SystemTime::now()), None);
}
