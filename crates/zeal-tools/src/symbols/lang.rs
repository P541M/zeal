//! Language grammar bindings, queries, and AST symbol extraction.

use crate::symbols::{Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use tracing::error;
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

const MAX_SIGNATURE_CHARS: usize = 160;
/// Symbols and references deeper in the syntax tree are left out, so that the time
/// for a file stays in proportion to its size.
const MAX_DEPTH: u32 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Rust,
    Python,
    TypeScript,
    Tsx,
}

impl Lang {
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "ts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            _ => None,
        }
    }

    fn language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        }
    }

    fn query(self) -> Option<&'static Query> {
        match self {
            Self::Rust => {
                static QUERY: OnceLock<Option<Query>> = OnceLock::new();
                QUERY
                    .get_or_init(|| compile_query(self, RUST_QUERY))
                    .as_ref()
            }
            Self::Python => {
                static QUERY: OnceLock<Option<Query>> = OnceLock::new();
                QUERY
                    .get_or_init(|| compile_query(self, PYTHON_QUERY))
                    .as_ref()
            }
            Self::TypeScript => {
                static QUERY: OnceLock<Option<Query>> = OnceLock::new();
                QUERY
                    .get_or_init(|| compile_query(self, TYPESCRIPT_QUERY))
                    .as_ref()
            }
            Self::Tsx => {
                static QUERY: OnceLock<Option<Query>> = OnceLock::new();
                QUERY
                    .get_or_init(|| compile_query(self, TYPESCRIPT_QUERY))
                    .as_ref()
            }
        }
    }
}

fn compile_query(lang: Lang, source: &str) -> Option<Query> {
    match Query::new(&lang.language(), source) {
        Ok(q) => Some(q),
        Err(err) => {
            error!(?lang, %err, "failed to compile tree-sitter symbol query");
            None
        }
    }
}

const RUST_QUERY: &str = r#"
(mod_item name: (identifier) @name) @def.module
(struct_item name: (type_identifier) @name) @def.struct
(enum_item name: (type_identifier) @name) @def.enum
(trait_item name: (type_identifier) @name) @def.trait
(type_item name: (type_identifier) @name) @def.type_alias
(function_item name: (identifier) @name) @def.function
(function_signature_item name: (identifier) @name) @def.function
(const_item name: (identifier) @name) @def.constant
(static_item name: (identifier) @name) @def.constant
(macro_definition name: (identifier) @name) @def.macro
[(identifier) (type_identifier)] @ref
"#;

const PYTHON_QUERY: &str = r#"
(class_definition name: (identifier) @name) @def.class
(function_definition name: (identifier) @name) @def.function
(identifier) @ref
"#;

const TYPESCRIPT_QUERY: &str = r#"
(class_declaration name: (type_identifier) @name) @def.class
(abstract_class_declaration name: (type_identifier) @name) @def.class
(interface_declaration name: (type_identifier) @name) @def.interface
(type_alias_declaration name: (type_identifier) @name) @def.type_alias
(enum_declaration name: (identifier) @name) @def.enum
(function_declaration name: (identifier) @name) @def.function
(method_definition name: [(property_identifier) (private_property_identifier)] @name) @def.method
(method_signature name: (property_identifier) @name) @def.method
(lexical_declaration
  (variable_declarator
    name: (identifier) @name
    value: (arrow_function))) @def.function
[(identifier) (type_identifier) (property_identifier)] @ref
"#;

pub(crate) struct ExtractedFile {
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) refs: HashSet<u64>,
}

/// Deterministic 64-bit FNV-1a hash for identifier names.
pub(crate) fn hash_ident(name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) fn extract_file(lang: Lang, rel_path: &str, source: &str) -> ExtractedFile {
    let Some(query) = lang.query() else {
        return ExtractedFile {
            symbols: Vec::new(),
            refs: HashSet::new(),
        };
    };

    let mut parser = Parser::new();
    if parser.set_language(&lang.language()).is_err() {
        return ExtractedFile {
            symbols: Vec::new(),
            refs: HashSet::new(),
        };
    }

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            symbols: Vec::new(),
            refs: HashSet::new(),
        };
    };

    let capture_names = query.capture_names();
    let mut cursor = QueryCursor::new();
    cursor.set_max_start_depth(Some(MAX_DEPTH));
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());

    let mut defs = Vec::new();
    let mut refs = HashSet::new();
    let mut seen_defs: HashSet<(usize, usize)> = HashSet::new();

    while let Some(m) = matches.next() {
        let mut def_node: Option<Node<'_>> = None;
        let mut def_kind: Option<SymbolKind> = None;
        let mut name_node: Option<Node<'_>> = None;

        for cap in m.captures {
            let Some(cap_name) = capture_names.get(cap.index as usize) else {
                continue;
            };
            if *cap_name == "ref" {
                if let Ok(text) = cap.node.utf8_text(source.as_bytes())
                    && !text.is_empty()
                {
                    refs.insert(hash_ident(text));
                }
            } else if *cap_name == "name" {
                name_node = Some(cap.node);
            } else if let Some(kind_str) = cap_name.strip_prefix("def.") {
                def_node = Some(cap.node);
                def_kind = parse_symbol_kind(kind_str);
            }
        }

        let (Some(def), Some(kind), Some(name)) = (def_node, def_kind, name_node) else {
            continue;
        };

        if seen_defs.insert((def.start_byte(), name.start_byte())) {
            defs.push((def, kind, name));
        }
    }

    let places = find_places(lang, &tree, &defs, source);
    let mut symbols = Vec::new();
    for (def, mut kind, name_n) in defs {
        let Some(place) = places.get(&def.id()) else {
            continue;
        };
        // Top-level arrow functions only in TypeScript/TSX.
        if def.kind() == "lexical_declaration" && !place.is_top_level {
            continue;
        }

        let Ok(name) = name_n.utf8_text(source.as_bytes()) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }

        if place.container.is_type && kind == SymbolKind::Function {
            kind = SymbolKind::Method;
        }

        let signature = extract_signature(def, source);
        let line = u32::try_from(def.start_position().row + 1).unwrap_or(u32::MAX);
        let end_line = u32::try_from(def.end_position().row + 1).unwrap_or(u32::MAX);

        symbols.push(Symbol {
            name: name.to_string(),
            kind,
            path: rel_path.to_string(),
            line,
            end_line,
            container: place.container.name.clone(),
            signature,
        });
    }

    symbols.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.name.cmp(&b.name)));
    ExtractedFile { symbols, refs }
}

fn parse_symbol_kind(s: &str) -> Option<SymbolKind> {
    match s {
        "module" => Some(SymbolKind::Module),
        "class" => Some(SymbolKind::Class),
        "struct" => Some(SymbolKind::Struct),
        "enum" => Some(SymbolKind::Enum),
        "trait" => Some(SymbolKind::Trait),
        "interface" => Some(SymbolKind::Interface),
        "type_alias" => Some(SymbolKind::TypeAlias),
        "function" => Some(SymbolKind::Function),
        "method" => Some(SymbolKind::Method),
        "constant" => Some(SymbolKind::Constant),
        "macro" => Some(SymbolKind::Macro),
        _ => None,
    }
}

/// Nearest enclosing impl type, class, trait, interface, or module.
#[derive(Clone, Default)]
struct Container {
    name: Option<String>,
    /// Functions in it are methods.
    is_type: bool,
}

struct Place {
    container: Container,
    is_top_level: bool,
}

/// Finds the surroundings of all `defs` in one walk down the tree. Looking up the
/// parents of each definition takes far too long in deeply nested files.
fn find_places(
    lang: Lang,
    tree: &Tree,
    defs: &[(Node<'_>, SymbolKind, Node<'_>)],
    source: &str,
) -> HashMap<usize, Place> {
    let wanted: HashSet<usize> = defs.iter().map(|(def, _, _)| def.id()).collect();
    let mut places = HashMap::new();
    let mut cursor = tree.walk();
    // Kind of each node above the current one, and the container inside of it.
    let mut above: Vec<(&'static str, Container)> = Vec::new();
    loop {
        let node = cursor.node();
        let container = above.last().map(|(_, inner)| inner.clone());
        let container = container.unwrap_or_default();
        if wanted.contains(&node.id()) {
            let is_top_level = match above.as_slice() {
                [_] => true,
                [_, (parent, _)] => *parent == "export_statement",
                _ => false,
            };
            places.insert(
                node.id(),
                Place {
                    container: container.clone(),
                    is_top_level,
                },
            );
        }
        if above.len() < MAX_DEPTH as usize && cursor.goto_first_child() {
            let inner = container_of(lang, node, source).unwrap_or(container);
            above.push((node.kind(), inner));
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return places;
            }
            above.pop();
        }
    }
}

/// Returns the container that `node` is for the definitions in it, if it is one.
fn container_of(lang: Lang, node: Node<'_>, source: &str) -> Option<Container> {
    let text = |field: &str| {
        let text = node
            .child_by_field_name(field)?
            .utf8_text(source.as_bytes());
        text.ok().map(clean_single_line)
    };
    let (name, is_type) = match (lang, node.kind()) {
        (Lang::Rust, "impl_item") => (text("type"), true),
        (Lang::Rust, "trait_item")
        | (Lang::Python, "class_definition")
        | (
            Lang::TypeScript | Lang::Tsx,
            "class_declaration" | "abstract_class_declaration" | "interface_declaration",
        ) => (text("name"), true),
        (Lang::Rust, "mod_item") | (Lang::TypeScript | Lang::Tsx, "internal_module" | "module") => {
            (Some(text("name")?), false)
        }
        _ => return None,
    };
    Some(Container { name, is_type })
}

fn extract_signature(def: Node<'_>, source: &str) -> String {
    let start = def.start_byte();
    let mut end = def.end_byte();

    if let Some(body) = def.child_by_field_name("body") {
        end = end.min(body.start_byte());
    }
    if let Some(value) = def.child_by_field_name("value") {
        end = end.min(value.start_byte());
    }

    let mut cursor = def.walk();
    for child in def.children(&mut cursor) {
        if matches!(
            child.kind(),
            "=" | "{"
                | "block"
                | "statement_block"
                | "declaration_list"
                | "field_declaration_list"
                | "enum_variant_list"
                | "class_body"
                | "interface_body"
                | "object_type"
                | "enum_body"
                | "token_tree"
        ) {
            end = end.min(child.start_byte());
        }
        // Python class/def header ends at `:` before the body.
        if child.kind() == ":" && matches!(def.kind(), "class_definition" | "function_definition") {
            end = end.min(child.start_byte());
        }
    }

    // For declarations that assign a value (`const`, `static`, `type`, `lexical_declaration`),
    // ensure nothing at or after `=` ever enters the signature.
    let header = without_default_values(def, start, end, source);
    let mut slice = header.as_str();
    if matches!(
        def.kind(),
        "const_item"
            | "static_item"
            | "type_item"
            | "type_alias_declaration"
            | "lexical_declaration"
    ) && let Some(eq_idx) = slice.find('=')
    {
        slice = &slice[..eq_idx];
    }

    let trimmed = slice.trim().trim_end_matches(';').trim();
    clean_single_line(trimmed)
}

/// Source from `start` to `end` with the default value of every parameter
/// replaced by `…`, because a default can hold a secret.
fn without_default_values(def: Node<'_>, start: usize, end: usize, source: &str) -> String {
    let mut defaults = Vec::new();
    let mut pending = vec![def];
    while let Some(node) = pending.pop() {
        if node.start_byte() >= end {
            continue;
        }
        let value = match node.kind() {
            "default_parameter"
            | "typed_default_parameter"
            | "required_parameter"
            | "optional_parameter" => node.child_by_field_name("value"),
            "assignment_pattern" | "object_assignment_pattern" => node.child_by_field_name("right"),
            _ => None,
        };
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        pending.extend(children.into_iter().filter(|child| Some(*child) != value));
        if let Some(value) = value {
            defaults.push(value.byte_range());
        }
    }
    defaults.sort_by_key(|range| range.start);

    let mut out = String::new();
    let mut copied_to = start;
    for range in defaults {
        out.push_str(source.get(copied_to..range.start).unwrap_or(""));
        out.push('…');
        copied_to = range.end;
    }
    out.push_str(source.get(copied_to..end).unwrap_or(""));
    out
}

fn clean_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_SIGNATURE_CHARS));
    let mut last_was_space = false;
    let mut count = 0usize;

    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_was_space && !out.is_empty() {
                if count >= MAX_SIGNATURE_CHARS {
                    break;
                }
                out.push(' ');
                count += 1;
                last_was_space = true;
            }
        } else if !ch.is_control() {
            if count >= MAX_SIGNATURE_CHARS {
                break;
            }
            out.push(ch);
            count += 1;
            last_was_space = false;
        }
    }

    while out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Lang, extract_file};

    #[test]
    fn deeply_nested_source_is_read_quickly() {
        let source = format!("impl T {{ {} }}", "fn a() { ".repeat(20_000));
        let file = extract_file(Lang::Rust, "a.rs", &source);
        assert!(file.symbols.len() < 200, "{}", file.symbols.len());

        let source = "mod m { impl T { fn a() { fn b() {} } } fn c() {} }";
        let symbols = extract_file(Lang::Rust, "a.rs", source).symbols;
        let container = |name: &str| {
            let symbol = symbols.iter().find(|s| s.name == name).expect(name);
            symbol.container.clone().unwrap_or_default()
        };
        assert_eq!(
            [container("a"), container("b"), container("c")],
            ["T", "T", "m"]
        );
        assert_eq!(container("m"), "");
    }
}
