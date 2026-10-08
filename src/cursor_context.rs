// ── Cursor context recovery for editor queries ───────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorContext {
    ImportPath {
        prefix: String,
        package: bool,
    },
    SelectiveImport {
        type_only: bool,
        package: bool,
        path: Option<String>,
        already: HashSet<String>,
        /// Absolute byte offset of the closing `}` in `source`, when present.
        close_at: Option<usize>,
    },
    CallArguments {
        callee: String,
        supplied: Vec<String>,
        active_parameter: u32,
        /// `Some(param)` when the cursor sits after `param:` of the current argument.
        value_of: Option<String>,
    },
    Expression,
    Suppressed,
}

fn import_context(source: &str, offset: usize) -> Option<EditorContext> {
    let (start, end) = statement_bounds(source, offset);
    let stmt = source.get(start..end)?;
    let local = offset.saturating_sub(start).min(stmt.len());
    let prefix = stmt.get(..local)?;
    let trimmed = stmt.trim_start();
    if !trimmed.starts_with("import ") && !trimmed.starts_with("import\n") {
        return None;
    }
    let package = trimmed.starts_with("import pkg ") || trimmed.starts_with("import pkg\n");

    // If the cursor is in a quoted import path, preserve that string as an
    // import-path context instead of suppressing ordinary string completion.
    let mut quote_open = None;
    let mut escaped = false;
    for (index, ch) in prefix.char_indices() {
        if escaped { escaped = false; continue; }
        if ch == '\\' { escaped = true; continue; }
        if ch == '"' {
            quote_open = if quote_open.is_some() { None } else { Some(index) };
        }
    }
    if let Some(open) = quote_open {
        let before = prefix[..open].trim_end();
        if before.ends_with("from") || (!before.contains('{') && before.starts_with("import")) {
            return Some(EditorContext::ImportPath {
                prefix: prefix[open + 1..].to_string(),
                package,
            });
        }
    }

    stmt.find('{')?;
    // Past the `{` and before any `}` the shared module owns the analysis.
    // Everywhere else in an import statement (before `{`, after `}`, odd
    // `import foo {` shapes) there are no identifier completions.
    let Some(cursor) = spar::intel::import_context(source, offset) else {
        return Some(EditorContext::Expression);
    };
    // The editor treats every comma segment as listed, including the one
    // under the cursor: the typed word, and the name before `as` in `a as |`.
    let mut already = cursor.already;
    if !cursor.typed.is_empty() {
        already.insert(cursor.typed);
    }
    if let Some(current) = cursor.current {
        already.insert(current);
    }
    let path = match cursor.target {
        spar::intel::ImportTarget::File(path) | spar::intel::ImportTarget::Package(path) => {
            Some(path)
        }
        spar::intel::ImportTarget::Missing => None,
    };

    Some(EditorContext::SelectiveImport {
        type_only: cursor.type_only,
        package: cursor.package,
        path,
        already,
        close_at: cursor.close_at,
    })
}

use spar::intel::cursor::{
    call_context as cursor_call_context, inside_string_interpolation, lexical_state_at,
    CursorLexicalState,
};
pub use spar::intel::cursor::{masked_code, split_top_level_arguments, statement_bounds};

fn call_context(source: &str, offset: usize) -> Option<EditorContext> {
    let call = cursor_call_context(source, offset)?;
    Some(EditorContext::CallArguments {
        callee: call.callee,
        supplied: call.supplied,
        active_parameter: call.active_parameter,
        value_of: call.value_of,
    })
}

fn editor_context(source: &str, _ast: Option<&Program>, offset: usize) -> EditorContext {
    let lexical = lexical_state_at(source, offset);
    if matches!(lexical, CursorLexicalState::LineComment | CursorLexicalState::BlockComment) {
        return EditorContext::Suppressed;
    }
    if let Some(context) = import_context(source, offset) {
        return context;
    }
    if lexical == CursorLexicalState::String && !inside_string_interpolation(source, offset) {
        return EditorContext::Suppressed;
    }
    if let Some(context) = call_context(source, offset) {
        return context;
    }
    EditorContext::Expression
}
