//! Cursor context for incomplete documents. Keep the enclosing entry when
//! the reader cannot yet build a project (for example, just after a colon).
use tower_lsp::lsp_types::Position;

pub struct Cursor<'a> {
    pub line: &'a str,
    pub column: usize,
    pub parents: Vec<&'a str>,
    pub siblings: Vec<&'a str>,
}

impl<'a> Cursor<'a> {
    pub fn new(source: &'a str, pos: Position) -> Option<Self> {
        let line = crate::position::line_at(source, pos.line)?;
        let column = crate::position::byte_column(line, pos.character)?;
        let line = code(line)?;
        if column > line.len() {
            return None;
        }
        let indent = |s: &str| s.len() - s.trim_start().len();
        let mut depth = indent(line);
        let mut parents = Vec::new();
        let mut siblings = Vec::new();
        let offset = line.as_ptr() as usize - source.as_ptr() as usize;
        for row in source[..offset].rsplit(['\r', '\n']) {
            let row = code(row)?;
            if row.trim().is_empty() {
                continue;
            }
            let n = indent(row);
            if n < depth {
                parents.push(row.trim());
                depth = n;
                if depth == 0 {
                    break;
                }
            } else if parents.is_empty() && n == depth && depth != 0 {
                siblings.push(row.trim());
            }
        }
        Some(Self {
            line,
            column,
            parents,
            siblings,
        })
    }
    pub fn parent(&self) -> &'a str {
        self.parents.first().copied().unwrap_or_default()
    }
    pub fn prefix(&self) -> &'a str {
        self.line[..self.column].trim_start()
    }
}

/// Split at unquoted, outer separators, retaining an unfinished last field.
pub fn split(text: &str, separator: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    text.split(move |c| {
        if escaped {
            escaped = false;
            return false;
        }
        if quoted && c == '\\' {
            escaped = true;
            return false;
        }
        if c == '"' {
            quoted = !quoted;
            return false;
        }
        if quoted {
            return false;
        }
        let boundary = depth == 0 && c == separator;
        match c {
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        boundary
    })
}

fn code(line: &str) -> Option<&str> {
    // The authored scanner bounds line length before parsing.
    if line.len() > 65536 {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if !quoted && line[i..].starts_with("//") {
            return Some(&line[..i]);
        }
    }
    Some(line)
}

pub fn name(text: &str) -> Option<String> {
    if text.starts_with('"') {
        serde_json::from_str(text).ok()
    } else {
        Some(text.to_owned())
    }
}

pub fn head(text: &str) -> &str {
    split(text, '|').next().unwrap_or_default().trim()
}
pub fn keyword(text: &str) -> &str {
    text.split_whitespace().next().unwrap_or_default()
}
pub fn symbol(text: &str) -> Option<String> {
    name(split(head(text), ' ').filter(|s| !s.is_empty()).nth(1)?)
}
pub fn is_clip(text: &str) -> bool {
    matches!(keyword(text), "@clip" | "@phrase" | "@pattern")
}
