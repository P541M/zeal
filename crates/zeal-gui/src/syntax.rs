//! Lightweight pure-Rust IDE syntax highlighter for the right-pane code viewer.

use crate::theme::{ThemeMode, ThemeTokens};
use gpui::{FontStyle, HighlightStyle};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyntaxLang {
    Rust,
    JsTs,
    Python,
    Json,
    Toml,
    Yaml,
    Markdown,
    Shell,
    CLike,
    Markup,
    Plain,
}

impl SyntaxLang {
    /// Infers a syntax language from the name after a Markdown code fence.
    #[must_use]
    pub(crate) fn from_fence(name: Option<&str>) -> Self {
        let Some(name) = name.and_then(|n| n.split([',', '{']).next()) else {
            return Self::Plain;
        };
        let name = name.to_ascii_lowercase();
        let ext = match name.as_str() {
            "rust" => "rs",
            "javascript" => "js",
            "typescript" => "ts",
            "python" => "py",
            "shell" | "shellscript" | "powershell" | "pwsh" => "sh",
            "golang" | "csharp" | "c#" | "c++" | "kotlin" => "c",
            "markdown" => "md",
            other => other,
        };
        Self::from_path(Some(&format!("fence.{ext}")))
    }

    /// Infers a syntax language from a file path's extension.
    #[must_use]
    pub(crate) fn from_path(path: Option<&str>) -> Self {
        let Some(ext) = path
            .and_then(|p| std::path::Path::new(p).extension())
            .and_then(|e| e.to_str())
        else {
            return Self::Plain;
        };
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Self::Rust,
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Self::JsTs,
            "py" | "pyi" => Self::Python,
            "json" | "jsonc" => Self::Json,
            "toml" | "ini" | "cfg" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "md" | "mdx" => Self::Markdown,
            "sh" | "bash" | "zsh" | "ps1" => Self::Shell,
            "c" | "h" | "cc" | "cpp" | "hpp" | "go" | "java" | "cs" | "swift" | "kt" | "sql" => {
                Self::CLike
            }
            "html" | "htm" | "xml" | "svg" | "css" | "scss" => Self::Markup,
            _ => Self::Plain,
        }
    }
}

/// [`highlight_code_line`] over every line, with ranges into the whole `code`.
#[must_use]
pub(crate) fn highlight_code_block(
    code: &str,
    lang: SyntaxLang,
    mode: ThemeMode,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut start = 0;
    let mut spans = Vec::new();
    for line in code.split('\n') {
        spans.extend(
            highlight_code_line(line, lang, mode)
                .into_iter()
                .map(|(range, style)| (start + range.start..start + range.end, style)),
        );
        start += line.len() + 1;
    }
    spans
}

#[derive(Debug, Clone, Copy)]
struct SyntaxPalette {
    keyword: u32,
    ty: u32,
    func: u32,
    string: u32,
    number: u32,
    comment: u32,
    attr: u32,
}

impl SyntaxPalette {
    fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                keyword: 0xC678DDFF, // soft lavender-violet
                ty: 0xE5C07BFF,      // warm gold
                func: 0x61AFEFFF,    // crisp sky blue
                string: 0x98C379FF,  // calm sage green
                number: 0xD19A66FF,  // warm peach
                comment: 0x6C7086FF, // muted slate
                attr: 0x56B6C2FF,    // soft teal
            },
            ThemeMode::Light => Self {
                keyword: 0x8839EFFF,
                ty: 0xB4690EFF,
                func: 0x1E66F5FF,
                string: 0x40A02BFF,
                number: 0xD96B27FF,
                comment: 0x8C8FA1FF,
                attr: 0x179299FF,
            },
        }
    }
}

fn color_style(packed: u32, italic: bool) -> HighlightStyle {
    HighlightStyle {
        color: Some(ThemeTokens::color(packed).into()),
        font_style: if italic {
            Some(FontStyle::Italic)
        } else {
            None
        },
        ..Default::default()
    }
}

/// Tokenizes a single line of source code into non-overlapping, sorted UTF-8
/// highlight spans suitable for `gpui::StyledText::with_highlights`.
#[must_use]
pub(crate) fn highlight_code_line(
    line: &str,
    lang: SyntaxLang,
    mode: ThemeMode,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if line.is_empty() || lang == SyntaxLang::Plain {
        return Vec::new();
    }

    let palette = SyntaxPalette::for_mode(mode);
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut spans: Vec<(Range<usize>, HighlightStyle)> = Vec::new();

    if lang == SyntaxLang::Markdown {
        let trimmed = line.trim_start();
        let lead = len - trimmed.len();
        if trimmed.starts_with('#') {
            spans.push((lead..len, color_style(palette.func, false)));
            return spans;
        }
        if trimmed.starts_with("```") {
            spans.push((lead..len, color_style(palette.comment, false)));
            return spans;
        }
        if trimmed.starts_with('>') {
            spans.push((lead..len, color_style(palette.comment, true)));
            return spans;
        }
    }

    // TOML section headers `[section]`
    if lang == SyntaxLang::Toml {
        let trimmed = line.trim_start();
        let lead = len - trimmed.len();
        if trimmed.starts_with('[')
            && let Some(end_rel) = trimmed.find(']')
        {
            spans.push((lead..(lead + end_rel + 1), color_style(palette.ty, false)));
            return spans;
        }
    }

    let mut i = 0usize;
    while i < len {
        let b = bytes[i];

        // Line comments: `//` for C-like/Rust/JS/TS/JSONC
        if b == b'/'
            && i + 1 < len
            && bytes[i + 1] == b'/'
            && matches!(
                lang,
                SyntaxLang::Rust | SyntaxLang::JsTs | SyntaxLang::CLike | SyntaxLang::Json
            )
        {
            spans.push((i..len, color_style(palette.comment, true)));
            break;
        }

        // Hash comments: `#` for Python, TOML, YAML, Shell
        if b == b'#'
            && matches!(
                lang,
                SyntaxLang::Python | SyntaxLang::Toml | SyntaxLang::Yaml | SyntaxLang::Shell
            )
        {
            spans.push((i..len, color_style(palette.comment, true)));
            break;
        }

        // Rust attributes `#[...]` or `#![...]`
        if b == b'#'
            && lang == SyntaxLang::Rust
            && ((i + 1 < len && bytes[i + 1] == b'[')
                || (i + 2 < len && bytes[i + 1] == b'!' && bytes[i + 2] == b'['))
        {
            let start = i;
            let mut end = i + 1;
            while end < len && bytes[end] != b']' {
                end += 1;
            }
            if end < len {
                end += 1;
            }
            spans.push((start..end, color_style(palette.attr, false)));
            i = end;
            continue;
        }

        // Decorators `@name` in Python / JS / TS
        if b == b'@' && matches!(lang, SyntaxLang::Python | SyntaxLang::JsTs) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if i > start + 1 {
                spans.push((start..i, color_style(palette.attr, false)));
                continue;
            }
        }

        // Quoted strings (`"`, `'`, `` ` ``)
        if b == b'"' || b == b'`' || (b == b'\'' && lang != SyntaxLang::Rust) {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // JSON object keys (`"key":`) get attribute/teal color instead of string green
            let is_json_key = lang == SyntaxLang::Json && {
                let mut k = i;
                while k < len && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                k < len && bytes[k] == b':'
            };
            let color = if is_json_key {
                palette.attr
            } else {
                palette.string
            };
            spans.push((start..i, color_style(color, false)));
            continue;
        }

        // Rust char literal `'a'` or lifetime `'a`
        if b == b'\'' && lang == SyntaxLang::Rust {
            let start = i;
            if i + 2 < len && bytes[i + 1] != b'\'' && bytes[i + 2] == b'\'' {
                i += 3;
                spans.push((start..i, color_style(palette.string, false)));
                continue;
            }
            if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                i += 4;
                spans.push((start..i, color_style(palette.string, false)));
                continue;
            }
            if i + 1 < len && is_ident_start(bytes[i + 1]) {
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                spans.push((start..i, color_style(palette.attr, true)));
                continue;
            }
        }

        // Numbers
        if b.is_ascii_digit() && (i == 0 || !is_ident_continue(bytes[i - 1])) {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            spans.push((start..i, color_style(palette.number, false)));
            continue;
        }

        // Identifiers, keywords, types, functions, macros
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];

            // Rust macro invocation `foo!`
            if lang == SyntaxLang::Rust && i < len && bytes[i] == b'!' {
                i += 1;
                spans.push((start..i, color_style(palette.attr, false)));
                continue;
            }

            if is_keyword(word, lang) {
                spans.push((start..i, color_style(palette.keyword, false)));
            } else if is_literal_keyword(word) {
                spans.push((start..i, color_style(palette.number, false)));
            } else if is_builtin_type(word, lang)
                || (word.bytes().next().is_some_and(|c| c.is_ascii_uppercase())
                    && word.bytes().any(|c| c.is_ascii_lowercase()))
            {
                spans.push((start..i, color_style(palette.ty, false)));
            } else {
                // Function call `ident(`
                let mut k = i;
                while k < len && bytes[k] == b' ' {
                    k += 1;
                }
                if k < len && bytes[k] == b'(' {
                    spans.push((start..i, color_style(palette.func, false)));
                } else if matches!(lang, SyntaxLang::Toml | SyntaxLang::Yaml)
                    && k < len
                    && (bytes[k] == b'=' || bytes[k] == b':')
                {
                    spans.push((start..i, color_style(palette.attr, false)));
                }
            }
            continue;
        }

        // Advance cleanly by UTF-8 char boundary
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    spans
}

const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_literal_keyword(word: &str) -> bool {
    matches!(
        word,
        "true"
            | "false"
            | "null"
            | "None"
            | "True"
            | "False"
            | "nil"
            | "undefined"
            | "self"
            | "Self"
            | "this"
    )
}

fn is_keyword(word: &str, lang: SyntaxLang) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "for"
                | "in"
                | "while"
                | "loop"
                | "if"
                | "else"
                | "match"
                | "return"
                | "break"
                | "continue"
                | "use"
                | "mod"
                | "crate"
                | "super"
                | "where"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "type"
                | "const"
                | "static"
                | "unsafe"
                | "extern"
                | "as"
                | "dyn"
        ),
        SyntaxLang::JsTs => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "import"
                | "export"
                | "from"
                | "default"
                | "class"
                | "extends"
                | "implements"
                | "interface"
                | "type"
                | "enum"
                | "async"
                | "await"
                | "new"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "typeof"
                | "keyof"
                | "readonly"
                | "as"
        ),
        SyntaxLang::Python => matches!(
            word,
            "def"
                | "class"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "in"
                | "while"
                | "break"
                | "continue"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "yield"
                | "async"
                | "await"
                | "lambda"
                | "and"
                | "or"
                | "not"
                | "is"
        ),
        SyntaxLang::CLike => matches!(
            word,
            "if" | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "return"
                | "break"
                | "continue"
                | "struct"
                | "class"
                | "enum"
                | "func"
                | "package"
                | "import"
                | "const"
                | "static"
                | "public"
                | "private"
                | "protected"
                | "void"
                | "select"
                | "from"
                | "where"
                | "SELECT"
                | "FROM"
                | "WHERE"
                | "INSERT"
                | "UPDATE"
                | "DELETE"
        ),
        SyntaxLang::Shell => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "function"
                | "export"
                | "local"
                | "return"
                | "exit"
        ),
        _ => false,
    }
}

fn is_builtin_type(word: &str, lang: SyntaxLang) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "str"
        ),
        SyntaxLang::JsTs => matches!(
            word,
            "string" | "number" | "boolean" | "void" | "any" | "unknown" | "never" | "object"
        ),
        SyntaxLang::Python => matches!(
            word,
            "int" | "str" | "float" | "bool" | "list" | "dict" | "set" | "tuple" | "bytes"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_keywords_strings_numbers_and_comments() {
        let line = r#"pub fn greet(n: usize) -> String { "hi".to_string() } // ok 42"#;
        let spans = highlight_code_line(line, SyntaxLang::Rust, ThemeMode::Dark);
        assert!(!spans.is_empty());
        // Spans must be strictly ordered and non-overlapping.
        for pair in spans.windows(2) {
            assert!(pair[0].0.end <= pair[1].0.start);
        }
        // Check `pub` and `fn` are highlighted and trailing comment reaches end of line.
        assert_eq!(spans[0].0, 0..3);
        assert_eq!(spans.last().map(|s| s.0.end), Some(line.len()));
    }

    #[test]
    fn fenced_blocks_use_the_file_viewer_colors() {
        let lang = SyntaxLang::from_fence(Some("Rust,ignore"));
        assert_eq!(lang, SyntaxLang::from_path(Some("a.rs")));
        assert_eq!(SyntaxLang::from_fence(Some("brainfuck")), SyntaxLang::Plain);
        let first = "// é";
        let block = highlight_code_block(&format!("{first}\nfn"), lang, ThemeMode::Dark);
        let line = highlight_code_line("fn", lang, ThemeMode::Dark);
        assert_eq!(block[1].0, first.len() + 1..first.len() + 3);
        assert_eq!(block[1].1, line[0].1);
    }

    #[test]
    fn handles_utf8_characters_safely() {
        let line = "let arrow = \"→\"; // café — résumé";
        let spans = highlight_code_line(line, SyntaxLang::Rust, ThemeMode::Light);
        for (range, _) in &spans {
            assert!(line.is_char_boundary(range.start));
            assert!(line.is_char_boundary(range.end));
        }
    }
}
