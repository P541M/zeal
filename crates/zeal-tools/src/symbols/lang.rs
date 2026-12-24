//! Language grammar bindings, queries, and AST symbol extraction.

use crate::symbols::{Symbol, SymbolKind};
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use tracing::error;
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator};

const MAX_SIGNATURE_CHARS: usize = 160;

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
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());

    let mut symbols = Vec::new();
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

        let (Some(def), Some(mut kind), Some(name_n)) = (def_node, def_kind, name_node) else {
            continue;
        };

        // Top-level arrow functions only in TypeScript/TSX.
        if matches!(lang, Lang::TypeScript | Lang::Tsx)
            && def.kind() == "lexical_declaration"
            && !is_ts_top_level(def)
        {
            continue;
        }

        if !seen_defs.insert((def.start_byte(), name_n.start_byte())) {
            continue;
        }

        let Ok(name) = name_n.utf8_text(source.as_bytes()) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }

        let (container, inside_type_or_trait) = find_enclosing_container(lang, def, source);
        if inside_type_or_trait && kind == SymbolKind::Function {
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
            container,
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

fn is_ts_top_level(node: Node<'_>) -> bool {
    match node.parent() {
        Some(p) if p.kind() == "program" => true,
        Some(p) if p.kind() == "export_statement" => {
            p.parent().is_some_and(|gp| gp.kind() == "program")
        }
        _ => false,
    }
}

/// Returns `(container_name, is_method_container)` for the nearest enclosing
/// impl type, class, trait, interface, or module.
fn find_enclosing_container(lang: Lang, node: Node<'_>, source: &str) -> (Option<String>, bool) {
    let mut cur = node.parent();
    while let Some(parent) = cur {
        match lang {
            Lang::Rust => match parent.kind() {
                "impl_item" => {
                    if let Some(ty) = parent.child_by_field_name("type")
                        && let Ok(text) = ty.utf8_text(source.as_bytes())
                    {
                        return (Some(clean_single_line(text)), true);
                    }
                    return (None, true);
                }
                "trait_item" => {
                    if let Some(name) = parent.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source.as_bytes())
                    {
                        return (Some(text.to_string()), true);
                    }
                    return (None, true);
                }
                "mod_item" => {
                    if let Some(name) = parent.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source.as_bytes())
                    {
                        return (Some(text.to_string()), false);
                    }
                }
                _ => {}
            },
            Lang::Python => {
                if parent.kind() == "class_definition" {
                    if let Some(name) = parent.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source.as_bytes())
                    {
                        return (Some(text.to_string()), true);
                    }
                    return (None, true);
                }
            }
            Lang::TypeScript | Lang::Tsx => match parent.kind() {
                "class_declaration" | "abstract_class_declaration" | "interface_declaration" => {
                    if let Some(name) = parent.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source.as_bytes())
                    {
                        return (Some(text.to_string()), true);
                    }
                    return (None, true);
                }
                "internal_module" | "module" => {
                    if let Some(name) = parent.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source.as_bytes())
                    {
                        return (Some(text.to_string()), false);
                    }
                }
                _ => {}
            },
        }
        cur = parent.parent();
    }
    (None, false)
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
