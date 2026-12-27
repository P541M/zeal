//! Pure accessibility tree snapshot renderer.

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use zeal_protocol::redact_secrets;

/// Nodes below this level are shown with the same indentation.
const MAX_INDENT_LEVELS: usize = 20;

/// Renders a CDP `Accessibility.getFullAXTree` response (or node array) into a
/// compact, indented text tree bounded to `max_chars` characters.
#[must_use]
pub fn render_tree(nodes: &Value, max_chars: usize) -> String {
    let list = match nodes.as_array() {
        Some(arr) => arr.as_slice(),
        None => match nodes.get("nodes").and_then(Value::as_array) {
            Some(arr) => arr.as_slice(),
            None => return String::new(),
        },
    };
    if list.is_empty() || max_chars == 0 {
        return String::new();
    }

    let mut by_id: HashMap<&str, &Value> = HashMap::with_capacity(list.len());
    let mut referenced_children: HashSet<&str> = HashSet::new();
    for node in list {
        if let Some(id) = node.get("nodeId").and_then(Value::as_str) {
            by_id.insert(id, node);
        }
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            for cid in children.iter().filter_map(Value::as_str) {
                referenced_children.insert(cid);
            }
        }
    }

    let mut roots: Vec<&str> = list
        .iter()
        .filter_map(|n| n.get("nodeId").and_then(Value::as_str))
        .filter(|id| !referenced_children.contains(id))
        .collect();
    if roots.is_empty()
        && let Some(first_id) = list[0].get("nodeId").and_then(Value::as_str)
    {
        roots.push(first_id);
    }

    let mut lines: Vec<String> = Vec::new();
    let mut visited: HashSet<&str> = HashSet::new();
    for root in roots {
        collect_lines(root, &by_id, &mut visited, &mut lines, max_chars);
    }

    join_with_budget(&lines, max_chars)
}

/// Walks the tree below `root` in document order. It keeps its own stack instead of calling
/// itself, because a page decides how deep its tree is.
fn collect_lines<'a>(
    root: &'a str,
    by_id: &HashMap<&'a str, &'a Value>,
    visited: &mut HashSet<&'a str>,
    lines: &mut Vec<String>,
    max_chars: usize,
) {
    let mut used: usize = lines.iter().map(|line| line.chars().count()).sum();
    let mut stack = vec![(root, 0usize)];
    while let Some((node_id, depth)) = stack.pop() {
        if !visited.insert(node_id) {
            continue;
        }
        let Some(node) = by_id.get(node_id) else {
            continue;
        };

        let ignored = node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next_depth = if ignored {
            depth
        } else {
            if used > max_chars {
                // Only counted for the notice at the end.
                if has_role(node) {
                    lines.push(String::new());
                }
            } else if let Some(line) = format_node(node, depth.min(MAX_INDENT_LEVELS)) {
                used += line.chars().count();
                lines.push(line);
            }
            depth + 1
        };

        // The nodes below a password field repeat what was typed into it.
        if is_protected(node) {
            continue;
        }
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            stack.extend(
                children
                    .iter()
                    .rev()
                    .filter_map(Value::as_str)
                    .map(|child| (child, next_depth)),
            );
        }
    }
}

fn has_role(node: &Value) -> bool {
    extract_ax_string(node.get("role")).is_some_and(|role| !role.is_empty())
}

/// Whether `node` is a field whose content must not be shown.
fn is_protected(node: &Value) -> bool {
    if extract_ax_string(node.get("role")).is_some_and(|r| r.eq_ignore_ascii_case("password")) {
        return true;
    }
    let Some(props) = node.get("properties").and_then(Value::as_array) else {
        return false;
    };
    props.iter().any(|prop| {
        let value = prop.get("value").and_then(|v| v.get("value"));
        match prop.get("name").and_then(Value::as_str) {
            Some("protected") => is_truthy(value),
            Some("autocomplete") => value
                .and_then(Value::as_str)
                .is_some_and(|s| s.to_ascii_lowercase().contains("password")),
            _ => false,
        }
    })
}

fn format_node(node: &Value, depth: usize) -> Option<String> {
    let role = extract_ax_string(node.get("role"))?;
    if role.is_empty() {
        return None;
    }

    let name = extract_ax_string(node.get("name")).unwrap_or_default();
    let value = extract_ax_string(node.get("value")).unwrap_or_default();
    let backend_id = node.get("backendDOMNodeId").and_then(Value::as_i64);

    let mut focusable = false;
    let mut focused = false;
    let mut disabled = false;
    let mut checked = false;
    let protected = is_protected(node);

    if let Some(props) = node.get("properties").and_then(Value::as_array) {
        for prop in props {
            let prop_name = prop.get("name").and_then(Value::as_str).unwrap_or("");
            let prop_val = prop.get("value").and_then(|v| v.get("value"));
            match prop_name {
                "focusable" => focusable |= is_truthy(prop_val),
                "focused" => focused |= is_truthy(prop_val),
                "disabled" => disabled |= is_truthy(prop_val),
                "checked" => checked |= is_truthy(prop_val),
                _ => {}
            }
        }
    }

    let mut line = String::new();
    for _ in 0..depth {
        line.push_str("  ");
    }
    line.push_str(&role);

    let clean_name = sanitize_inline(&name);
    if !clean_name.is_empty() {
        line.push_str(" \"");
        line.push_str(&clean_name);
        line.push('"');
    }

    if let Some(id) = backend_id
        && (focusable || is_interactive_role(&role))
    {
        line.push_str(&format!(" [ref={id}]"));
    }

    if !value.is_empty() {
        if protected {
            line.push_str(" value=[hidden]");
        } else {
            let clean_val = sanitize_inline(&value);
            line.push_str(" value=\"");
            line.push_str(&clean_val);
            line.push('"');
        }
    }

    let mut flags = Vec::new();
    if checked {
        flags.push("checked");
    }
    if disabled {
        flags.push("disabled");
    }
    if focused {
        flags.push("focused");
    }
    if !flags.is_empty() {
        line.push_str(" (");
        line.push_str(&flags.join("|"));
        line.push(')');
    }

    Some(line)
}

fn extract_ax_string(field: Option<&Value>) -> Option<String> {
    let v = field?;
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let inner = v.get("value")?;
    if let Some(s) = inner.as_str() {
        Some(s.to_string())
    } else if inner.is_number() || inner.is_boolean() {
        Some(inner.to_string())
    } else {
        None
    }
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "checkbox"
            | "radio"
            | "combobox"
            | "listbox"
            | "option"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "tab"
            | "switch"
            | "slider"
            | "spinbutton"
            | "treeitem"
    )
}

fn sanitize_inline(text: &str) -> String {
    let redacted = redact_secrets(text);
    redacted
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('"', "\\\"")
}

fn join_with_budget(lines: &[String], max_chars: usize) -> String {
    let total_chars: usize = lines
        .iter()
        .enumerate()
        .map(|(idx, l)| l.chars().count() + usize::from(idx > 0))
        .sum();
    if total_chars <= max_chars {
        return lines.join("\n");
    }

    let mut out = String::new();
    let mut used = 0usize;
    let mut included = 0usize;

    for (idx, line) in lines.iter().enumerate() {
        let remaining_if_stop_here = lines.len() - idx;
        let remaining_after = lines.len() - (idx + 1);
        let sep = usize::from(idx > 0);
        let line_chars = line.chars().count();
        let notice_after = if remaining_after > 0 {
            format!("\n[cut: {remaining_after} more nodes]")
                .chars()
                .count()
        } else {
            0
        };

        if used + sep + line_chars + notice_after <= max_chars {
            if sep > 0 {
                out.push('\n');
                used += 1;
            }
            out.push_str(line);
            used += line_chars;
            included += 1;
        } else {
            let notice = if included > 0 {
                format!("\n[cut: {remaining_if_stop_here} more nodes]")
            } else {
                format!("[cut: {remaining_if_stop_here} more nodes]")
            };
            if used + notice.chars().count() <= max_chars {
                out.push_str(&notice);
            } else {
                // Fallback if even the notice barely fits.
                let prefix_budget = max_chars.saturating_sub(notice.chars().count());
                let trimmed: String = out.chars().take(prefix_budget).collect();
                out = format!("{trimmed}{notice}");
                if out.chars().count() > max_chars {
                    out = out.chars().take(max_chars).collect();
                }
            }
            return out;
        }
    }

    out
}
