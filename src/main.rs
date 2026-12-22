//! Spar Language Server — speaks LSP over stdio.

mod attribute_intelligence;
mod diagnostics;
mod task_context;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use diagnostics::{naming_warning_to_diagnostic, spar_error_to_diagnostic};
use spar::ast::{FuncStmt, Program, SparType, TopLevelItem};
use spar::evaluator::EvalResult;
use spar::formatter::{format_program, format_source, FormatConfig};
use spar::intel::chain::{local_names_at, parse_chain_tokens, type_of_chain, Chain, ScopeName};
#[cfg(test)]
use spar::intel::chain::{parse_type_tokens, ScopeNameKind};
use spar::intel::repair::{blank_statement_around, repair_source};
use spar::lexer::Lexer;
use spar::loader::ImportLoader;
use spar::parser::Parser;
#[cfg(test)]
use spar::resolver::Resolver;
use spar::resolver::{
    EnumEntry, FunctionEntry, FunctionGroupEntry, GlobalEntry, StructEntry, SymbolTable, TypeEntry,
};
use spar::typechecker::TypeChecker;
use spar::{Compilation, CompileOptions, Compiler, Span, SparError};

use tokio::sync::Mutex;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

fn format_document_source(source: &str) -> Option<String> {
    format_source(source).ok()
}

fn document_end_position(source: &str) -> Position {
    let line = source.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let last_line = source.rsplit('\n').next().unwrap_or("");
    Position {
        line,
        character: last_line.encode_utf16().count() as u32,
    }
}

const FOUNDATION_BUILD_TAG: &str = "intelligence-core-v6";

fn spar_ls_version() -> String {
    format!(
        "spar-ls {} ({})",
        env!("CARGO_PKG_VERSION"),
        FOUNDATION_BUILD_TAG
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StartupMode {
    Serve,
    Version,
    Help,
    FormatFile(PathBuf),
}

fn startup_mode_from_args<I, S>(args: I) -> std::result::Result<StartupMode, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut args = args.into_iter().map(Into::into);
    let Some(first) = args.next() else {
        return Ok(StartupMode::Serve);
    };

    match first.as_str() {
        "--stdio" => {
            // Clients differ: vscode-languageclient appends its own `--stdio` for
            // stdio transport, so a repeated flag is normal. `--clientProcessId=N`
            // is the other flag standard clients add; both are safe to ignore.
            for extra in args {
                if extra != "--stdio" && !extra.starts_with("--clientProcessId=") {
                    return Err(format!("unexpected argument after --stdio: {extra}"));
                }
            }
            Ok(StartupMode::Serve)
        }
        "--version" | "-V" => Ok(StartupMode::Version),
        "--help" | "-h" => Ok(StartupMode::Help),
        "--format-file" => {
            let Some(path) = args.next() else {
                return Err("--format-file requires a path".to_string());
            };
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument after format path: {extra}"));
            }
            Ok(StartupMode::FormatFile(PathBuf::from(path)))
        }
        other => Err(format!("unknown argument: {other}")),
    }
}

fn format_file_for_probe(path: &std::path::Path) -> std::result::Result<String, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    format_source(&source)
        .map_err(|error| format!("failed to format {} safely: {error}", path.display()))
}

fn print_cli_help() {
    eprintln!(
        "{}\n\nUSAGE:\n    spar-ls [--stdio]\n    spar-ls --version\n    spar-ls --format-file <path>\n\n--format-file runs the exact safe formatter used by the LSP and writes the formatted source to stdout.",
        spar_ls_version()
    );
}

// ── Type display helper ───────────────────────────────────────────────────────

fn format_spar_type(ty: &SparType) -> String {
    spar::typechecker::display_type(ty)
}

/// True for a name the compiler generated itself, never one the user could
/// have typed. `loader_scope::isolate` mangles every declaration a selective
/// import (`import pkg { a, b } from "...";`) doesn't explicitly name to
/// `sparModule<hash>Name` (or `SparModule<hash>Name` for an uppercase-led
/// name) before splicing it into the importing file's own program — but a
/// *private helper the requested item's body calls* still has to travel
/// along with it for typechecking/evaluation to work, so it lands as a real
/// entry in `SymbolTable.functions`/`.structs`/`.enums` for that file, under
/// its mangled name, even though it never appears anywhere in the user's own
/// source. Any hover/completion/go-to-definition surface that enumerates
/// those maps (rather than looking up one already-known name) must skip
/// these — otherwise the compiler's internal plumbing leaks into the editor
/// as a stray, hex-suffixed suggestion the user never wrote and can't use.
fn is_internal_dependency_name(name: &str) -> bool {
    name.starts_with("sparModule") || name.starts_with("SparModule")
}

// ── Inferred-type resolution ────────────────────────────────────────────────
/// Resolve nested fields through the same substituted struct metadata as constructors.
fn resolve_shape_for_path(
    symbols: &SymbolTable,
    path: &[String],
) -> Option<Vec<spar::ast::TypeField>> {
    let mut owner = SparType::Named(path.first()?.clone());
    for field in &path[1..] {
        owner = spar::typechecker::TypeChecker::field_type(&owner, field, symbols)?;
    }
    spar::typechecker::TypeChecker::fields_for_type(&owner, symbols).map(|(_, fields)| fields)
}

use spar::intel::member::format_type_field_shape;

/// The display string for a field whose `FieldEntry.ty` is `None` —
/// resolves the real type from the binding chain. Falls back to
/// "struct" only if nothing in the chain can be traced (shouldn't
/// normally happen for valid code, since `ty: None` only parses under a
/// binding in the first place).
fn resolve_field_type_display(symbols: &SymbolTable, path: &[String], field_name: &str) -> String {
    resolve_shape_for_path(symbols, path)
        .and_then(|fields| {
            fields
                .iter()
                .find(|f| f.name == field_name)
                .map(|tf| format_type_field_shape(&tf.shape))
        })
        .unwrap_or_else(|| "Record".to_string())
}

// ── Text utilities ────────────────────────────────────────────────────────────

/// True when `pos` names a line that exists in `source` and a column that
/// does not run past that line's end (in UTF-16 code units, as LSP counts).
fn position_is_within_document(source: &str, pos: Position) -> bool {
    source
        .split('\n')
        .nth(pos.line as usize)
        .is_some_and(|line| pos.character as usize <= line.encode_utf16().count())
}

/// Return the identifier (alphanumeric + `_`) at a zero-indexed LSP Position.
pub fn word_at_position(source: &str, pos: Position) -> String {
    if !position_is_within_document(source, pos) {
        return String::new();
    }
    let offset = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |at| at + 1);
    let line_end = source[offset..]
        .find('\n')
        .map(|relative| offset + relative)
        .unwrap_or(source.len());
    let line = &source[line_start..line_end];
    let relative = offset.saturating_sub(line_start).min(line.len());
    let is_ident = |ch: char| ch.is_alphanumeric() || ch == '_';

    let mut char_offsets = line.char_indices().map(|(i, _)| i).collect::<Vec<_>>();
    char_offsets.push(line.len());
    let mut index = match char_offsets.binary_search(&relative) {
        Ok(i) => i.min(char_offsets.len().saturating_sub(2)),
        Err(i) => i
            .saturating_sub(1)
            .min(char_offsets.len().saturating_sub(2)),
    };
    let chars = line.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return String::new();
    }
    if index >= chars.len() {
        index = chars.len() - 1;
    }
    if !is_ident(chars[index]) {
        if index > 0 && relative == line.len() && is_ident(chars[index - 1]) {
            index -= 1;
        } else {
            return String::new();
        }
    }
    let mut start = index;
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let mut end = index + 1;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    chars[start..end].iter().collect()
}

/// Returns the path segments immediately before the word at `pos`, e.g. for
/// `base::Minor::port` with cursor on `port`, returns `["base", "Minor"]`.
pub fn path_prefix_before_word(source: &str, pos: Position) -> Option<Vec<String>> {
    let offset = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |at| at + 1);
    let before = &source[line_start..offset];
    let chars = before.chars().collect::<Vec<_>>();
    let mut i = chars.len();
    while i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
        i -= 1;
    }
    if i < 2 || chars[i - 1] != ':' || chars[i - 2] != ':' {
        return None;
    }
    let prefix = chars[..i - 2].iter().collect::<String>();
    let segments = prefix
        .split("::")
        .map(|part| {
            part.chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        })
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (!segments.is_empty()).then_some(segments)
}

/// Returns true when `pos` falls inside a nested block comment.
pub fn is_cursor_in_block_comment(source: &str, pos: Position) -> bool {
    let target = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_line = false;
    let mut escaped = false;
    while i < target {
        let byte = bytes[i];
        let next = bytes.get(i + 1).copied();
        if in_line {
            if byte == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if depth > 0 {
            if byte == b'/' && next == Some(b'*') {
                depth += 1;
                i += 2;
                continue;
            }
            if byte == b'*' && next == Some(b'/') {
                depth = depth.saturating_sub(1);
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if byte == b'/' && next == Some(b'/') {
            in_line = true;
            i += 2;
            continue;
        }
        if byte == b'/' && next == Some(b'*') {
            depth = 1;
            i += 2;
            continue;
        }
        if byte == b'"' {
            in_string = true;
        }
        i += 1;
    }
    depth > 0
}

/// If the text before `pos` ends with `seg1::seg2::`, return those segments.
pub fn path_before_cursor(source: &str, pos: Position) -> Option<Vec<String>> {
    if !position_is_within_document(source, pos) {
        return None;
    }
    let offset = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |at| at + 1);
    let text_before = &source[line_start..offset];
    if !text_before.ends_with("::") {
        return None;
    }
    let without_suffix = &text_before[..text_before.len() - 2];
    let segments = without_suffix
        .split("::")
        .map(|part| {
            part.chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        })
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (!segments.is_empty()).then_some(segments)
}

fn path_and_prefix_before_cursor(source: &str, pos: Position) -> Option<(Vec<String>, String)> {
    if !position_is_within_document(source, pos) {
        return None;
    }
    let offset = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let before = &source[..offset];
    let prefix = before
        .rsplit(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .next()
        .unwrap_or("");
    let base_pos = byte_offset_to_lsp_position(source, offset - prefix.len());
    path_before_cursor(source, base_pos).map(|path| (path, prefix.to_string()))
}

/// Returns `true` if the cursor is immediately after a bare `:` type annotation.
pub fn is_in_type_position(source: &str, pos: Position) -> bool {
    if !position_is_within_document(source, pos) {
        return false;
    }
    let offset = lsp_pos_to_byte_offset(source, pos).min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |at| at + 1);
    let trimmed = source[line_start..offset].trim_end();
    trimmed.ends_with(':') && !trimmed.ends_with("::")
}

/// Convert a zero-indexed LSP Position to a byte offset in `source`.
pub fn lsp_pos_to_byte_offset(source: &str, pos: Position) -> usize {
    let mut line_start = 0usize;
    let mut current_line = 0u32;
    for (index, ch) in source.char_indices() {
        if current_line == pos.line {
            break;
        }
        if ch == '\n' {
            current_line += 1;
            line_start = index + ch.len_utf8();
        }
    }
    if current_line != pos.line {
        return source.len();
    }

    let line_end = source[line_start..]
        .find('\n')
        .map(|relative| line_start + relative)
        .unwrap_or(source.len());
    let mut utf16 = 0u32;
    for (relative, ch) in source[line_start..line_end].char_indices() {
        let next = utf16 + ch.len_utf16() as u32;
        if next > pos.character {
            return line_start + relative;
        }
        utf16 = next;
        if utf16 == pos.character {
            return line_start + relative + ch.len_utf8();
        }
    }
    line_end
}

include!("hover.rs");
include!("completion.rs");
include!("definition.rs");
include!("references.rs");
include!("semantic_tokens.rs");
include!("client_capabilities.rs");
include!("workspace_index.rs");
include!("cursor_context.rs");
include!("import_intelligence.rs");
include!("signature_help.rs");
include!("symbols.rs");
include!("rename.rs");
include!("code_actions.rs");
include!("code_lens.rs");
include!("shell_semantic.rs");
include!("decoder_intelligence.rs");
include!("scope_completion.rs");
include!("member_completion.rs");
include!("typed_intel.rs");
// ── Import hover / completion helpers ────────────────────────────────────────

fn imported_symbol_visible(symbols: &SymbolTable, path: &[String], name: &str) -> bool {
    if path.is_empty() {
        return symbols
            .functions
            .get(name)
            .is_some_and(|entry| !entry.is_private)
            || symbols
                .globals
                .get(name)
                .is_some_and(|entry| matches!(entry, GlobalEntry::Var { exported: true, .. }))
            || symbols
                .structs
                .get(&vec![name.to_owned()])
                .is_some_and(|entry| entry.exported && !entry.private)
            || symbols.types.get(name).is_some_and(|entry| entry.exported)
            || symbols.enums.get(name).is_some_and(|entry| entry.exported)
            || symbols
                .function_groups
                .get(name)
                .is_some_and(|entry| !entry.is_private);
    }
    if path.len() == 1 {
        if let Some(group) = symbols.function_groups.get(&path[0]) {
            return !group.is_private
                && group
                    .functions
                    .get(name)
                    .is_some_and(|entry| !entry.is_private);
        }
        if let Some(enumeration) = symbols.enums.get(&path[0]) {
            return enumeration.exported
                && enumeration.variants.iter().any(|variant| variant == name);
        }
    }
    let Some(root) = symbols.structs.get(&vec![path[0].clone()]) else {
        return false;
    };
    if !root.exported || root.private {
        return false;
    }
    if path.len() == 1
        && symbols
            .methods
            .get(&path[0])
            .and_then(|methods| methods.get(name))
            .is_some_and(|method| !method.function.is_private)
    {
        return true;
    }
    symbols.structs.get(path).is_some_and(|entry| {
        entry
            .fields
            .get(name)
            .is_some_and(|field| !field.is_private)
            || symbols
                .structs
                .get(&[path, &[name.to_owned()]].concat())
                .is_some_and(|child| child.exported && !child.private)
    })
}

fn format_import_hover(alias: &str, sym: &SymbolTable) -> String {
    let mut lines: Vec<String> = vec![format!("// import alias: {}", alias)];
    for (name, entry) in &sym.functions {
        if !entry.is_private {
            let params = entry
                .params
                .iter()
                .map(|(n, t)| format!("{}: {}", n, format_spar_type(t)))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "fn {}({}) -> {}",
                name,
                params,
                format_spar_type(&entry.ret)
            ));
        }
    }
    for (path, struct_entry) in &sym.structs {
        if struct_entry.exported && !struct_entry.private {
            let field_names: Vec<_> = struct_entry
                .fields
                .iter()
                .filter(|(_, field)| !field.is_private)
                .map(|(name, _)| name.clone())
                .collect();
            lines.push(format!(
                "struct {} {{ {} }}",
                path.join("."),
                field_names.join(", ")
            ));
        }
    }
    for (name, entry) in &sym.globals {
        if let GlobalEntry::Var {
            exported: true, ty, ..
        } = entry
        {
            lines.push(format!("export var {}: {}", name, format_spar_type(ty)));
        }
    }
    format!("```spar\n{}\n```", lines.join("\n"))
}

fn import_completion_items(sym: &SymbolTable) -> Vec<CompletionItem> {
    let mut items: Vec<CompletionItem> = vec![];
    for (path, struct_entry) in &sym.structs {
        if struct_entry.exported && !struct_entry.private {
            if let Some(name) = path.first() {
                let fields: Vec<_> = struct_entry
                    .fields
                    .iter()
                    .filter(|(_, field)| !field.is_private)
                    .map(|(name, _)| name.clone())
                    .collect();
                items.push(CompletionItem {
                    label: name.clone(),
                    kind: Some(CompletionItemKind::MODULE),
                    detail: Some(format!("struct ({})", fields.join(", "))),
                    ..Default::default()
                });
            }
        }
    }
    for (name, entry) in &sym.functions {
        if !entry.is_private {
            let params = entry
                .params
                .iter()
                .map(|(n, t)| format!("{}: {}", n, format_spar_type(t)))
                .collect::<Vec<_>>()
                .join(", ");
            items.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some(format!("({}) -> {}", params, format_spar_type(&entry.ret))),
                insert_text: Some(format!("{}($1)", name)),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            });
        }
    }
    for (name, entry) in &sym.globals {
        if let GlobalEntry::Var {
            exported: true, ty, ..
        } = entry
        {
            items.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some(format_spar_type(ty)),
                ..Default::default()
            });
        }
    }
    items
}

include!("document.rs");

// ── LSP helpers ───────────────────────────────────────────────────────────────

fn base_dir_from_uri(uri: &Url) -> std::path::PathBuf {
    uri.to_file_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

#[cfg(test)]
fn analyze_single_file(
    source: &str,
    program: Program,
    mut errors: Vec<SparError>,
) -> DocumentState {
    let sym = match Resolver::new().resolve(&program, &[]) {
        Ok(s) => s,
        Err(e) => {
            errors.extend(e);
            return DocumentState {
                source: source.to_string(),
                version: None,
                ast: Some(program),
                attributes: None,
                symbols: None,
                import_symbols: HashMap::new(),
                import_paths: HashMap::new(),
                spliced_import_decls: Vec::new(),
                spliced_import_symbols: HashMap::new(),
                spliced_import_paths: HashMap::new(),
                result: None,
                errors,
                warnings: Vec::new(),
                lints: Vec::new(),
                last_good_symbols: None,
                repaired_symbols: None,
                last_good_import_symbols: HashMap::new(),
            };
        }
    };
    if let Err(e) = TypeChecker::check(&program, &sym) {
        errors.extend(e);
    }
    let warnings = sym.warnings.clone();
    DocumentState {
        source: source.to_string(),
        version: None,
        ast: Some(program),
        attributes: None,
        symbols: Some(sym),
        import_symbols: HashMap::new(),
        import_paths: HashMap::new(),
        spliced_import_decls: Vec::new(),
        spliced_import_symbols: HashMap::new(),
        spliced_import_paths: HashMap::new(),
        result: None,
        errors,
        warnings,
        lints: Vec::new(),
        last_good_symbols: None,
        repaired_symbols: None,
        last_good_import_symbols: HashMap::new(),
    }
}

/// Returns the canonical absolute paths of every resolved source import in
/// this document. Paths come from compiler resolution rather than being
/// rebuilt from raw import strings, so package imports, extensionless local
/// imports, and selective imports all participate in the reverse import graph.
fn extract_imported_paths(state: &DocumentState) -> Vec<PathBuf> {
    state
        .import_paths
        .values()
        .chain(state.spliced_import_paths.values())
        .filter_map(|path| path.canonicalize().ok())
        .collect()
}

include!("backend.rs");
fn advertised_server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                    include_text: Some(false),
                })),
                ..Default::default()
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        code_lens_provider: Some(CodeLensOptions {
            resolve_provider: Some(false),
        }),
        inlay_hint_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(
                [":", "{", ".", "(", ",", "\"", "/", "|", ">"]
                    .iter()
                    .map(|c| c.to_string())
                    .collect(),
            ),
            resolve_provider: Some(true),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".to_string(), ",".to_string(), ":".to_string()]),
            retrigger_characters: None,
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: TOKEN_TYPES.to_vec(),
                    token_modifiers: TOKEN_MODIFIERS.to_vec(),
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                range: Some(false),
                ..Default::default()
            },
        )),
        document_formatting_provider: Some(OneOf::Left(true)),
        ..Default::default()
    }
}

// ── LanguageServer implementation ─────────────────────────────────────────────

impl SparLanguageServer {
    async fn process_did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        let version = params.text_document.version;
        if self.pending_versions.lock().await.get(&uri) != Some(&version) {
            return;
        }
        if self
            .documents
            .lock()
            .await
            .get(&uri)
            .and_then(|state| state.version)
            .is_some_and(|current| version <= current)
        {
            return;
        }
        if let Some(change) = params.content_changes.into_iter().last() {
            let src = change.text;
            let base = base_dir_from_uri(&uri);
            let overlays = self.open_import_overlays().await;

            // Read previous last-good symbols before releasing lock.
            let (prev_good_sym, prev_good_imports) = {
                let docs = self.documents.lock().await;
                if let Some(prev) = docs.get(&uri) {
                    let sym = prev
                        .last_good_symbols
                        .clone()
                        .or_else(|| prev.symbols.clone());
                    let imp = if !prev.last_good_import_symbols.is_empty() {
                        prev.last_good_import_symbols.clone()
                    } else {
                        prev.import_symbols.clone()
                    };
                    (sym, imp)
                } else {
                    (None, HashMap::new())
                }
            };

            let analyze_uri = uri.clone();
            let mut state = match tokio::task::spawn_blocking(move || {
                analyze_uri
                    .to_file_path()
                    .ok()
                    .map(|path| Self::analyze_path_with_overlays(&src, &path, &overlays))
                    .unwrap_or_else(|| Self::analyze(&src, &base))
            })
            .await
            {
                Ok(state) => state,
                Err(error) => {
                    self.client
                        .log_message(MessageType::ERROR, format!("spar analysis failed: {error}"))
                        .await;
                    return;
                }
            };
            state.version = Some(version);
            if state.symbols.is_some() {
                state.last_good_symbols = state.symbols.clone();
                state.last_good_import_symbols = state.import_symbols.clone();
            } else {
                state.last_good_symbols = prev_good_sym;
                state.last_good_import_symbols = prev_good_imports;
            }

            let canon = uri.to_file_path().ok().and_then(|p| p.canonicalize().ok());
            let import_update = state
                .ast
                .is_some()
                .then(|| {
                    canon
                        .clone()
                        .map(|path| (path, extract_imported_paths(&state)))
                })
                .flatten();
            let diags = state.diagnostics();
            let pending = self.pending_versions.lock().await;
            if pending.get(&uri) != Some(&version) {
                return;
            }
            let mut documents = self.documents.lock().await;
            let Some(current) = documents.get(&uri) else {
                return;
            };
            if current.version.is_some_and(|current| version <= current) {
                return;
            }
            self.index_document(&uri, &state).await;
            documents.insert(uri.clone(), state);
            drop(documents);
            drop(pending);
            if self.pending_versions.lock().await.get(&uri) != Some(&version) {
                return;
            }
            self.publish_diagnostics(uri, diags, Some(version)).await;
            if let Some((canon, imports)) = import_update {
                self.update_importers(&canon, &imports).await;
            }
            if let Some(canon) = canon {
                self.propagate_to_importers(&canon).await;
            }
        }
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for SparLanguageServer {
    #[allow(deprecated)]
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        // Normalize optional client features from standard LSP capabilities only.
        *self.client_features.lock().await = ClientFeatureSupport::from_initialize(&params);

        // Store workspace root for later file scan.
        let root = params
            .root_uri
            .clone()
            .and_then(|u| u.to_file_path().ok())
            .or_else(|| {
                params
                    .workspace_folders
                    .as_deref()
                    .and_then(|wf| wf.first())
                    .and_then(|f| f.uri.to_file_path().ok())
            });
        *self.workspace_root.lock().await = root;

        Ok(InitializeResult {
            capabilities: advertised_server_capabilities(),
            server_info: Some(ServerInfo {
                name: "spar-ls".to_string(),
                version: Some(format!(
                    "{} ({})",
                    env!("CARGO_PKG_VERSION"),
                    FOUNDATION_BUILD_TAG
                )),
            }),
        })
    }

    async fn initialized(&self, _params: InitializedParams) {
        self.client
            .log_message(
                MessageType::INFO,
                format!("{} initialized", spar_ls_version()),
            )
            .await;

        // Register a watcher only when the client advertises the standard
        // dynamic-registration capability. Minimal LSP clients must not be
        // sent an unsupported client/registerCapability request.
        if self
            .client_features
            .lock()
            .await
            .watched_files_dynamic_registration
        {
            let registration = Registration {
                id: "spar-file-watcher".to_string(),
                method: "workspace/didChangeWatchedFiles".to_string(),
                register_options: Some(
                    serde_json::to_value(DidChangeWatchedFilesRegistrationOptions {
                        watchers: vec![FileSystemWatcher {
                            glob_pattern: GlobPattern::String("**/*.spar".to_string()),
                            kind: None,
                        }],
                    })
                    .unwrap(),
                ),
            };
            let _ = self.client.register_capability(vec![registration]).await;
        }

        // Seed standard-library exports for import completion/auto-import, then
        // scan the user workspace. This is compiler analysis only: no code runs.
        let index_started = std::time::Instant::now();
        self.index_bundled_stdlib().await;

        // Scan workspace and push diagnostics for all .spar files.
        let root = self.workspace_root.lock().await.clone();
        if let Some(root_dir) = root {
            self.scan_workspace(&root_dir).await;
        }
        self.client
            .log_message(
                MessageType::INFO,
                format!(
                    "[spar-ls] workspace_index_ms={}",
                    index_started.elapsed().as_millis()
                ),
            )
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        let src = params.text_document.text;
        let version = params.text_document.version;
        let base = base_dir_from_uri(&uri);
        let overlays = self.open_import_overlays().await;
        let mut state = uri
            .to_file_path()
            .ok()
            .map(|path| Self::analyze_path_with_overlays(&src, &path, &overlays))
            .unwrap_or_else(|| Self::analyze(&src, &base));
        state.version = Some(version);
        // Update reverse import map.
        if state.ast.is_some() {
            if let Ok(file_path) = uri.to_file_path() {
                if let Ok(canon) = file_path.canonicalize() {
                    let imports = extract_imported_paths(&state);
                    self.update_importers(&canon, &imports).await;
                }
            }
        }
        self.client
            .log_message(
                tower_lsp::lsp_types::MessageType::INFO,
                format!(
                    "[spar-ls] did_open: symbols={} import_aliases=[{}] errors={}",
                    state.symbols.is_some(),
                    state
                        .import_symbols
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(","),
                    state.errors.len()
                ),
            )
            .await;
        if state.symbols.is_some() {
            state.last_good_symbols = state.symbols.clone();
            state.last_good_import_symbols = state.import_symbols.clone();
        }
        let diags = state.diagnostics();
        let opened_path = uri
            .to_file_path()
            .ok()
            .and_then(|path| path.canonicalize().ok());
        self.index_document(&uri, &state).await;
        self.documents.lock().await.insert(uri.clone(), state);
        self.pending_versions
            .lock()
            .await
            .insert(uri.clone(), version);
        self.publish_diagnostics(uri, diags, Some(version)).await;
        if let Some(path) = opened_path {
            self.propagate_to_importers(&path).await;
        }
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = &params.text_document.uri;
        let version = params.text_document.version;
        let Some(source) = params.content_changes.last().map(|change| &change.text) else {
            return;
        };
        let mut pending = self.pending_versions.lock().await;
        if pending.get(uri).is_some_and(|current| version <= *current) {
            return;
        }
        let mut documents = self.documents.lock().await;
        let Some(state) = documents.get_mut(uri) else {
            return;
        };
        // Requests arriving during analysis must use the new buffer, never old AST spans.
        state.source.clone_from(source);
        state.ast = None;
        state.attributes = None;
        state.repaired_symbols = None;
        pending.insert(uri.clone(), version);
        drop(documents);
        drop(pending);
        let server = self.clone();
        tokio::spawn(async move {
            // Coalesce rapid edits before starting expensive import analysis.
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            server.process_did_change(params).await;
        });
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        self.pending_versions.lock().await.remove(&uri);
        self.documents.lock().await.remove(&uri);
        let path = uri.to_file_path().ok();
        let identity = path
            .as_ref()
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()));

        // The workspace index must stop reflecting unsaved editor contents as
        // soon as the document closes. Restore the on-disk declaration set if
        // the file still exists; otherwise remove the module entirely.
        let disk_state = uri
            .to_file_path()
            .ok()
            .and_then(|path| {
                std::fs::read_to_string(&path)
                    .ok()
                    .map(|source| (path, source))
            })
            .map(|(path, source)| Self::analyze_path(&source, &path));
        let disk_imports = disk_state
            .as_ref()
            .map(extract_imported_paths)
            .unwrap_or_default();
        if let Some(state) = disk_state {
            self.index_document(&uri, &state).await;
        } else {
            self.remove_indexed_document(&uri).await;
        }

        self.client.publish_diagnostics(uri, vec![], None).await;
        if let Some(identity) = identity {
            self.update_importers(&identity, &disk_imports).await;
            self.propagate_to_importers(&identity).await;
        }
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let uri = params.text_document.uri;
        let base = base_dir_from_uri(&uri);

        // The editor's open buffer is the current source of truth during a save.
        let open_source = self
            .documents
            .lock()
            .await
            .get(&uri)
            .map(|state| state.source.clone());
        let src = match params.text.or(open_source).or_else(|| {
            uri.to_file_path()
                .ok()
                .and_then(|path| std::fs::read_to_string(path).ok())
        }) {
            Some(s) => s,
            None => return,
        };

        // Read previous last-good state so hover/completion survive a failed save.
        let (prev_good_sym, prev_good_imports, version) = {
            let docs = self.documents.lock().await;
            if let Some(prev) = docs.get(&uri) {
                let sym = prev
                    .last_good_symbols
                    .clone()
                    .or_else(|| prev.symbols.clone());
                let imp = if !prev.last_good_import_symbols.is_empty() {
                    prev.last_good_import_symbols.clone()
                } else {
                    prev.import_symbols.clone()
                };
                (sym, imp, prev.version)
            } else {
                (None, HashMap::new(), None)
            }
        };

        let overlays = self.open_import_overlays().await;
        let mut state = uri
            .to_file_path()
            .ok()
            .map(|path| Self::analyze_path_with_overlays(&src, &path, &overlays))
            .unwrap_or_else(|| Self::analyze(&src, &base));
        state.version = version;
        if state.symbols.is_some() {
            state.last_good_symbols = state.symbols.clone();
            state.last_good_import_symbols = state.import_symbols.clone();
        } else {
            state.last_good_symbols = prev_good_sym;
            state.last_good_import_symbols = prev_good_imports;
        }

        let import_update = (state.ast.is_some())
            .then(|| uri.to_file_path().ok().and_then(|p| p.canonicalize().ok()))
            .flatten()
            .map(|canon| (canon, extract_imported_paths(&state)));
        let diags = state.diagnostics();
        let mut documents = self.documents.lock().await;
        if documents
            .get(&uri)
            .is_some_and(|current| current.version != version || current.source != src)
        {
            return;
        }
        self.index_document(&uri, &state).await;
        if documents.contains_key(&uri) {
            documents.insert(uri.clone(), state);
        }
        drop(documents);
        self.publish_diagnostics(uri, diags, version).await;
        if let Some((canon, imports)) = import_update {
            self.update_importers(&canon, &imports).await;
            self.propagate_to_importers(&canon).await;
        }
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        for change in params.changes {
            if change.typ == FileChangeType::CREATED || change.typ == FileChangeType::CHANGED {
                // Treat like a save: re-analyse and propagate.
                let params2 = DidSaveTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri: change.uri },
                    text: None,
                };
                self.did_save(params2).await;
            } else if change.typ == FileChangeType::DELETED {
                let uri = change.uri;
                // The file no longer exists, so canonicalize its surviving
                // parent and retain its reverse-import edges for propagation.
                let path_opt = uri.to_file_path().ok().map(|path| {
                    path.parent()
                        .and_then(|parent| parent.canonicalize().ok())
                        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
                        .unwrap_or(path)
                });
                self.documents.lock().await.remove(&uri);
                self.remove_indexed_document(&uri).await;
                self.client.publish_diagnostics(uri, vec![], None).await;
                if let Some(path) = path_opt {
                    self.update_importers(&path, &[]).await;
                    self.propagate_to_importers(&path).await;
                }
            }
        }
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        self.hover_raw(params).await.map(clean_lsp::hover)
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        self.completion_raw(params).await.map(clean_lsp::completion)
    }

    async fn completion_resolve(&self, item: CompletionItem) -> Result<CompletionItem> {
        self.completion_resolve_raw(item)
            .await
            .map(clean_lsp::completion_resolve)
    }

    async fn signature_help(&self, params: SignatureHelpParams) -> Result<Option<SignatureHelp>> {
        self.signature_help_raw(params)
            .await
            .map(clean_lsp::signature_help)
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let hierarchical = self
            .client_features
            .lock()
            .await
            .hierarchical_document_symbols;
        Ok(Some(document_symbol_response(&uri, state, hierarchical)))
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        let index = self.workspace_index.lock().await;
        Ok(Some(workspace_symbols(&index, &params.query)))
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let uri = params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let index = self.workspace_index.lock().await;
        let Some(target) = semantic_target_at(&uri, state, pos, &index) else {
            return Ok(None);
        };
        let highlights = semantic_occurrences_in_document(&uri, state, &target, &index)
            .into_iter()
            .map(|occurrence| DocumentHighlight {
                range: occurrence.range,
                kind: Some(match occurrence.role {
                    SemanticOccurrenceRole::Read => DocumentHighlightKind::READ,
                    SemanticOccurrenceRole::Write | SemanticOccurrenceRole::Declaration => {
                        DocumentHighlightKind::WRITE
                    }
                }),
            })
            .collect::<Vec<_>>();
        Ok((!highlights.is_empty()).then_some(highlights))
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let uri = params.text_document.uri;
        let pos = params.position;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let index = self.workspace_index.lock().await;
        let root = self.workspace_root.lock().await.clone();
        Ok(prepare_rename_at(&uri, state, pos, &index, root.as_deref()))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let new_name = params.new_name;
        let docs = self.documents.lock().await;
        let index = self.workspace_index.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let Some(target) = semantic_target_at(&uri, state, pos, &index) else {
            return Ok(None);
        };
        let indexed = index.find_by_id(&target.id.0);
        if !is_valid_rename(indexed, &new_name) {
            return Ok(None);
        }
        let root = self.workspace_root.lock().await.clone();
        if !declaration_is_editable(&target, root.as_deref()) {
            return Ok(None);
        }

        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        let candidate_uris = if target.local_decl_byte.is_some() || target.alias_scope.is_some() {
            vec![uri.clone()]
        } else {
            let mut uris = index.modules.keys().cloned().collect::<Vec<_>>();
            if !uris.contains(&uri) {
                uris.push(uri.clone());
            }
            uris
        };
        for candidate_uri in candidate_uris {
            if let Some(open_state) = docs.get(&candidate_uri) {
                let occurrences =
                    semantic_occurrences_in_document(&candidate_uri, open_state, &target, &index);
                if !occurrences.is_empty() {
                    changes.insert(
                        candidate_uri.clone(),
                        occurrences
                            .into_iter()
                            .map(|occurrence| TextEdit {
                                range: occurrence.range,
                                new_text: new_name.clone(),
                            })
                            .collect(),
                    );
                }
                continue;
            }
            let Ok(path) = candidate_uri.to_file_path() else {
                continue;
            };
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let disk_state = SparLanguageServer::analyze_path(&source, &path);
            let occurrences =
                semantic_occurrences_in_document(&candidate_uri, &disk_state, &target, &index);
            if !occurrences.is_empty() {
                changes.insert(
                    candidate_uri.clone(),
                    occurrences
                        .into_iter()
                        .map(|occurrence| TextEdit {
                            range: occurrence.range,
                            new_text: new_name.clone(),
                        })
                        .collect(),
                );
            }
        }
        for edits in changes.values_mut() {
            edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
        }
        Ok((!changes.is_empty()).then_some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
            change_annotations: None,
        }))
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let uri = params.text_document.uri;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let index = self.workspace_index.lock().await;
        let mut actions = code_actions_for_unresolved(
            state,
            &index,
            &uri,
            params.range,
            &params.context.diagnostics,
        );
        actions.extend(task_bracket_quick_fixes(
            state,
            &uri,
            &params.context.diagnostics,
        ));
        actions.extend(missing_derive_impl_quick_fixes(
            state,
            &uri,
            params.range,
            &params.context.diagnostics,
        ));
        actions.extend(missing_trait_methods_quick_fixes(
            state,
            &uri,
            params.range,
            &params.context.diagnostics,
        ));
        actions.extend(insert_explicit_type_actions(state, &uri, params.range));
        actions.extend(lint_quick_fixes(
            state,
            &uri,
            params.range,
            &params.context.diagnostics,
        ));
        Ok((!actions.is_empty()).then_some(actions))
    }

    async fn code_lens(&self, params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        let uri = params.text_document.uri;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let lenses = run_code_lenses(state, &uri);
        Ok((!lenses.is_empty()).then_some(lenses))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&params.text_document.uri) else {
            return Ok(None);
        };
        let hints = inferred_type_hints(state, params.range);
        Ok((!hints.is_empty()).then_some(hints))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let index = self.workspace_index.lock().await;
        Ok(indexed_definition_at(&uri, state, pos, &index).map(GotoDefinitionResponse::Scalar))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let include_declaration = params.context.include_declaration;
        let locations = self.references_at(&uri, pos, include_declaration).await;
        Ok(if locations.is_empty() {
            None
        } else {
            Some(locations)
        })
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let raw = build_semantic_raw_tokens(state);
        Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
            result_id: None,
            data: encode_semantic_tokens(&raw),
        })))
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri;
        let docs = self.documents.lock().await;
        let state = match docs.get(&uri) {
            Some(s) => s,
            None => return Ok(None),
        };
        if state.ast.is_none() {
            return Ok(None); // parse failed — fail soft, not as LSP error
        }

        let Some(formatted) = format_document_source(&state.source) else {
            return Ok(None);
        };

        let full_range = Range {
            start: Position {
                line: 0,
                character: 0,
            },
            end: document_end_position(&state.source),
        };

        Ok(Some(vec![TextEdit {
            range: full_range,
            new_text: formatted,
        }]))
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let mode = match startup_mode_from_args(std::env::args().skip(1)) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("spar-ls: {message}");
            print_cli_help();
            std::process::exit(2);
        }
    };

    match mode {
        StartupMode::Version => {
            println!("{}", spar_ls_version());
            return;
        }
        StartupMode::Help => {
            print_cli_help();
            return;
        }
        StartupMode::FormatFile(path) => {
            match format_file_for_probe(&path) {
                Ok(formatted) => print!("{formatted}"),
                Err(message) => {
                    eprintln!("spar-ls: {message}");
                    std::process::exit(1);
                }
            }
            return;
        }
        StartupMode::Serve => {}
    }

    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();

    let (service, socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });

    Server::new(stdin, stdout, socket).serve(service).await;
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod intelligence_tests;

#[cfg(test)]
mod pattern_intelligence_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: u32, character: u32) -> Position {
        Position { line, character }
    }

    #[test]
    fn edit_sequence_clears_diagnostics_and_restores_symbols() {
        let invalid = SparLanguageServer::analyze(
            "export var port: int = \"wrong\";",
            std::path::Path::new("."),
        );
        assert_eq!(invalid.diagnostics().len(), 1);

        let corrected =
            SparLanguageServer::analyze("export var port: int = 8080;", std::path::Path::new("."));
        assert!(corrected.diagnostics().is_empty());
        assert!(corrected.symbols.unwrap().globals.contains_key("port"));
    }

    #[test]
    fn lowercase_constant_is_a_spanned_warning_without_compilation_error() {
        let state = SparLanguageServer::analyze(
            "const retryLimit: int = 3;\nfn main() -> int { return retryLimit; };",
            std::path::Path::new("."),
        );
        assert!(state.errors.is_empty(), "{:?}", state.errors);
        let diagnostics = state.diagnostics();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let warning = &diagnostics[0];
        assert_eq!(warning.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(warning.range.start, Position::new(0, 0));
        assert!(warning.message.contains("ALL_UPPER_CASE"));
        assert!(warning.message.contains("RETRY_LIMIT"));
    }

    #[test]
    fn constant_warning_remains_visible_beside_resolve_error() {
        let state = SparLanguageServer::analyze(
            "const retryLimit: int = 3;\nfn main() -> int { return missingValue; };",
            std::path::Path::new("."),
        );
        let diagnostics = state.diagnostics();
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == Some(DiagnosticSeverity::WARNING)
                && diagnostic.message.contains("retryLimit")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == Some(DiagnosticSeverity::ERROR)
                && diagnostic.message.contains("missingValue")
        }));
    }

    #[test]
    fn block_comment_detection_outside_comment() {
        let src = "var x = 1;";
        assert!(!is_cursor_in_block_comment(src, pos(0, 5)));
    }

    #[test]
    fn block_comment_detection_inside_closed_comment() {
        let src = "/* hello */ var x = 1;";
        assert!(!is_cursor_in_block_comment(src, pos(0, 15)));
    }

    #[test]
    fn block_comment_detection_inside_open_comment() {
        let src = "/* hello\nworld";
        assert!(is_cursor_in_block_comment(src, pos(1, 2)));
    }

    #[test]
    fn block_comment_detection_nested() {
        let src = "/* outer /* inner */";
        // cursor after inner closes — still in outer
        assert!(is_cursor_in_block_comment(src, pos(0, 20)));
    }

    #[test]
    fn block_comment_detection_nested_fully_closed() {
        let src = "/* outer /* inner */ */ var";
        assert!(!is_cursor_in_block_comment(src, pos(0, 24)));
    }

    #[test]
    fn block_comment_detection_slash_star_in_string_ignored() {
        let src = "var s = \"/* not a comment\"; var";
        assert!(!is_cursor_in_block_comment(src, pos(0, 28)));
    }

    #[test]
    fn block_comment_detection_slash_star_in_line_comment_ignored() {
        let src = "// /* not block\nvar x";
        assert!(!is_cursor_in_block_comment(src, pos(1, 3)));
    }

    fn task_completion_labels(src: &str, marker: &str) -> Vec<String> {
        let offset = src.find(marker).expect("completion marker");
        let tokens = Lexer::new(src).tokenize().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        let symbols = Resolver::new().resolve(&program, &[]).expect("resolve");
        task_completion_items(src, Some(&symbols), offset)
            .expect("task completion context")
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    fn task_completion_labels_no_ast(src: &str, marker: &str) -> Vec<String> {
        let offset = src.find(marker).expect("completion marker");
        let symbols = resolve_src("");
        task_completion_items(src, Some(&symbols), offset)
            .expect("task completion context")
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    #[test]
    fn empty_task_body_offers_metadata_fields_without_a_valid_ast() {
        let src = "task Deploy {\n    /* complete here */\n};\n";
        let labels = task_completion_labels_no_ast(src, "/* complete here */");
        for expected in ["description", "quiet", "dependsOn", "run"] {
            assert!(
                labels.contains(&expected.to_string()),
                "missing {expected}: {labels:?}"
            );
        }
        assert!(!labels.contains(&"shell".to_string()));
    }

    /// Completion labels at the `|` cursor marker, with no AST and no symbols.
    fn task_labels_at_cursor(marked: &str) -> Option<Vec<String>> {
        let offset = marked.find('|').expect("cursor marker");
        let src = marked.replacen('|', "", 1);
        task_completion_items(&src, None, offset)
            .map(|items| items.into_iter().map(|item| item.label).collect())
    }

    #[test]
    fn task_body_does_not_offer_the_removed_shell_field_and_offers_run_variants() {
        let labels = task_labels_at_cursor("task X {\n    |").unwrap();
        assert!(!labels.contains(&"shell".to_string()));
        for expected in ["run", "run bash", "run windows", "run bash macos"] {
            assert!(
                labels.contains(&expected.to_string()),
                "missing {expected}: {labels:?}"
            );
        }
    }

    #[test]
    fn taken_os_slots_are_not_offered_again_regardless_of_shell() {
        let labels =
            task_labels_at_cursor("task X {\n    run bash windows { a; };\n    |").unwrap();
        assert!(!labels.contains(&"run windows".to_string()), "{labels:?}");
        assert!(
            !labels.contains(&"run bash windows".to_string()),
            "{labels:?}"
        );
        assert!(labels.contains(&"run linux".to_string()));
        assert!(labels.contains(&"run".to_string()));
    }

    #[test]
    fn run_header_offers_shells_then_os_words_then_nothing() {
        let first = task_labels_at_cursor("task X {\n    run |").unwrap();
        assert_eq!(first, ["spar", "bash", "linux", "macos", "windows"]);
        let after_shell = task_labels_at_cursor("task X {\n    run bash |").unwrap();
        assert_eq!(after_shell, ["linux", "macos", "windows"]);
        let after_os = task_labels_at_cursor("task X {\n    run bash linux |").unwrap();
        assert!(after_os.is_empty());
        let taken = task_labels_at_cursor("task X {\n    run linux { a; };\n    run |").unwrap();
        assert!(!taken.contains(&"linux".to_string()), "{taken:?}");
    }

    #[test]
    fn boolean_fields_offer_true_and_false() {
        for field in ["quiet", "default", "private"] {
            let labels = task_labels_at_cursor(&format!("task X {{\n    {field}: |")).unwrap();
            assert_eq!(labels, ["true", "false"], "{field}");
        }
    }

    #[test]
    fn depends_on_offers_other_tasks_even_before_the_file_parses() {
        let src_with_cursor = "task Build { run { a; }; };\ntask Deploy {\n    dependsOn: [|";
        let offset = src_with_cursor.find('|').unwrap();
        let src = src_with_cursor.replacen('|', "", 1);
        let symbols = resolve_src("task Build { run { a; }; };\ntask Deploy { run { b; }; };\n");
        let labels: Vec<String> = task_completion_items(&src, Some(&symbols), offset)
            .unwrap()
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(labels, ["Build"]);
    }

    #[test]
    fn interpolation_in_native_and_bash_bodies_offers_only_task_params() {
        for header in ["run", "run bash"] {
            let marked = format!(
                "var region: string = \"w\";\ntask Deploy(environment: string, *extra: string) {{\n    {header} {{ echo ${{|"
            );
            let labels = task_labels_at_cursor(&marked).unwrap();
            assert_eq!(labels, ["environment", "extra"], "{header}");
        }
    }

    #[test]
    fn bash_bodies_offer_nothing_but_native_bodies_fall_through() {
        assert_eq!(
            task_labels_at_cursor("task X {\n    run bash { ec|").unwrap(),
            Vec::<String>::new()
        );
        assert!(task_labels_at_cursor("task X {\n    run { ec|").is_none());
    }

    #[test]
    fn outside_tasks_task_completion_stays_out_of_the_way() {
        assert!(task_labels_at_cursor("var x: int = 1;\n|").is_none());
        assert!(task_labels_at_cursor("task X { run { a; }; };\n|").is_none());
    }

    #[test]
    fn task_params_type_position_falls_through_to_the_generic_type_completions() {
        assert!(task_labels_at_cursor("task X(a: |").is_none());
    }

    #[test]
    fn completion_suggests_missing_task_metadata_fields() {
        let src = concat!(
            "task Deploy {\n",
            "    description: \"Deploy the app\";\n",
            "    quiet: true;\n",
            "    /* complete here */\n",
            "    run { echo deploy; };\n",
            "};\n",
        );
        let labels = task_completion_labels(src, "/* complete here */");
        assert!(labels.contains(&"dependsOn".to_string()));
        assert!(labels.contains(&"env".to_string()));
        assert!(!labels.contains(&"description".to_string()));
        assert!(!labels.contains(&"quiet".to_string()));
        assert!(!labels.contains(&"run".to_string()));
    }

    #[test]
    fn completion_still_offers_run_when_only_labeled_blocks_exist() {
        let src = concat!(
            "task Deploy {\n",
            "    description: \"Deploy the app\";\n",
            "    /* complete here */\n",
            "    run windows { echo win; };\n",
            "};\n",
        );
        let labels = task_completion_labels(src, "/* complete here */");
        assert!(
            labels.contains(&"run".to_string()),
            "a task with only a labeled run block and no bare default must still offer 'run'"
        );
    }

    #[test]
    fn completion_suggests_other_tasks_inside_depends_on() {
        let src = concat!(
            "task Build { run { cargo build; }; };\n",
            "task Test { run { cargo test; }; };\n",
            "task Deploy { dependsOn: [Build]; run { echo deploy; }; };\n",
        );
        let offset = src.find("Build]; run").expect("dependency") + "Build".len();
        let tokens = Lexer::new(src).tokenize().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        let symbols = Resolver::new().resolve(&program, &[]).expect("resolve");
        let labels = task_completion_items(src, Some(&symbols), offset)
            .expect("dependsOn completion")
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>();
        assert!(labels.contains(&"Build".to_string()));
        assert!(labels.contains(&"Test".to_string()));
        assert!(!labels.contains(&"Deploy".to_string()));
    }

    #[test]
    fn completion_only_suggests_task_params_in_run_interpolation() {
        let src = concat!(
            "var environment: string = \"global\";\n",
            "var region: string = \"west\";\n",
            "task Deploy(environment: string) { run bash { echo ${environment}; }; };\n",
        );
        let offset = src.rfind("environment}").expect("interpolation") + 2;
        let tokens = Lexer::new(src).tokenize().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        let symbols = Resolver::new().resolve(&program, &[]).expect("resolve");
        let items =
            task_completion_items(src, Some(&symbols), offset).expect("interpolation completion");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "environment");
        assert!(!items.iter().any(|item| item.label == "region"));
    }

    #[test]
    fn completion_recovers_task_params_immediately_after_interpolation_start() {
        let valid = "task Deploy(environment: string, *extra: string) { run { echo ok; }; };\n";
        let symbols = resolve_src(valid);
        let src = "task Deploy(environment: string, *extra: string) { run { echo ${";
        // A native body's `${` takes any Spar expression, so the task's
        // parameters are offered by the general expression completion (see
        // `run_interpolation_params`) rather than exclusively here.
        assert!(
            task_completion_items(src, Some(&symbols), src.len()).is_none(),
            "native interpolation falls through to expression completion"
        );
        let params = run_interpolation_params(src, src.len())
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>();
        assert_eq!(params, ["environment", "extra"]);
    }

    #[test]
    fn completion_after_dot_suggests_fields_of_named_type() {
        let symbols = resolve_src("struct Human { name: string; age: int; }; var person: Human = Human(name: \"Ada\", age: 36);");
        let items = member_completion_items("person.", "person.".len(), &symbols)
            .expect("member completion context");

        assert_eq!(
            items
                .iter()
                .map(|item| (item.label.as_str(), item.kind))
                .collect::<Vec<_>>(),
            [
                ("name", Some(CompletionItemKind::FIELD)),
                ("age", Some(CompletionItemKind::FIELD)),
            ]
        );
    }

    #[test]
    fn completion_after_dot_on_a_declaration_does_not_offer_instance_fields() {
        let symbols = resolve_src("struct Environment { terminal: string; launcher: string; };");
        let items =
            member_completion_items("Environment.", "Environment.".len(), &symbols).unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn completion_after_dot_suggests_variants_of_enum_typed_value() {
        let symbols = resolve_src(concat!(
            "enum Device { Ios, Android };\n",
            "var device: Device = Device::Ios;\n",
        ));
        let items = member_completion_items("device.", "device.".len(), &symbols)
            .expect("member completion context");

        assert_eq!(
            items
                .iter()
                .map(|item| (item.label.as_str(), item.kind))
                .collect::<Vec<_>>(),
            [
                ("Ios", Some(CompletionItemKind::ENUM_MEMBER)),
                ("Android", Some(CompletionItemKind::ENUM_MEMBER)),
            ]
        );
    }

    #[test]
    fn completion_after_dot_suggests_function_group_members() {
        let symbols = resolve_src(concat!(
            "functionGroup Convert {\n",
            "    function toText(value: int) -> string { return string(value: value); }\n",
            "    function toBool(value: string) -> bool { return bool(value: value); }\n",
            "};\n",
        ));
        let items = member_completion_items("Convert.", "Convert.".len(), &symbols)
            .expect("member completion context");

        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|item| {
            item.label == "toText" && item.kind == Some(CompletionItemKind::FUNCTION)
        }));
        assert!(items.iter().any(|item| {
            item.label == "toBool" && item.kind == Some(CompletionItemKind::FUNCTION)
        }));
    }

    #[test]
    fn completion_after_double_colon_suggests_enum_variants() {
        let symbols = resolve_src(concat!(
            "export enum Devices {\n",
            "    Ios,\n",
            "    Android,\n",
            "};\n",
        ));
        let items = enum_or_group_path_completions(&symbols, "Devices")
            .expect("enum path completion context");

        assert_eq!(
            items
                .iter()
                .map(|item| (item.label.as_str(), item.kind))
                .collect::<Vec<_>>(),
            [
                ("Ios", Some(CompletionItemKind::ENUM_MEMBER)),
                ("Android", Some(CompletionItemKind::ENUM_MEMBER)),
            ]
        );
    }

    #[test]
    fn completion_after_double_colon_suggests_function_group_members() {
        let symbols = resolve_src(concat!(
            "functionGroup EdgeInsect {\n",
            "    function only() -> [int] { return [1]; }\n",
            "    function semantic(hor: float) -> [int] { return [1]; }\n",
            "};\n",
        ));
        let items = enum_or_group_path_completions(&symbols, "EdgeInsect")
            .expect("function group path completion context");

        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|item| {
            item.label == "only" && item.kind == Some(CompletionItemKind::FUNCTION)
        }));
        assert!(items.iter().any(|item| {
            item.label == "semantic" && item.kind == Some(CompletionItemKind::FUNCTION)
        }));
    }

    #[test]
    fn completion_after_double_colon_on_unknown_name_is_none() {
        let symbols = resolve_src("export var port: int = 8080;\n");
        assert!(enum_or_group_path_completions(&symbols, "NotAThing").is_none());
    }

    fn task_hover(src: &str, needle: &str, occurrence: usize) -> String {
        let offset = src
            .match_indices(needle)
            .nth(occurrence)
            .map(|(offset, _)| offset + 1)
            .expect("hover target");
        let tokens = Lexer::new(src).tokenize().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        task_hover_at_offset(&program, src, offset, needle).expect("task hover")
    }

    #[test]
    fn hover_on_task_name_shows_signature_and_description() {
        let src = concat!(
            "task Build { run { cargo build; }; };\n",
            "task Deploy(environment: string = \"staging\", *extra: string) {\n",
            "    description: \"Deploy to an environment\";\n",
            "    dependsOn: [Build];\n",
            "    run { ./deploy.sh ${environment} ${extra}; };\n",
            "};\n",
        );
        let hover = task_hover(src, "Deploy", 0);
        assert!(hover.contains("task Deploy(environment: string = \"staging\", *extra: string)"));
        assert!(hover.contains("Deploy to an environment"));
        assert!(hover.contains("Depends on: `Build`"));
    }

    #[test]
    fn hover_on_task_param_declaration_shows_default_and_variadic_marker() {
        let src = concat!(
            "task Deploy(environment: string = \"staging\", *extra: string) {\n",
            "    run { ./deploy.sh ${environment} ${extra}; };\n",
            "};\n",
        );
        let environment = task_hover(src, "environment", 0);
        assert!(environment.contains("environment: string = \"staging\""));
        let extra = task_hover(src, "extra", 0);
        assert!(extra.contains("*extra: string"));
    }

    #[test]
    fn hover_on_task_param_interpolation_matches_declaration_hover() {
        let src = concat!(
            "task Deploy(environment: string = \"staging\") {\n",
            "    run { ./deploy.sh ${environment}; };\n",
            "};\n",
        );
        assert_eq!(
            task_hover(src, "environment", 0),
            task_hover(src, "environment", 1)
        );
    }

    #[test]
    fn hover_on_task_dependson_shows_referenced_task_signature() {
        let src = concat!(
            "task Build { description: \"Compile\"; run { cargo build; }; };\n",
            "task Test {\n",
            "    dependsOn: [Build];\n",
            "    run { cargo test; };\n",
            "};\n",
        );
        // `Build` inside `dependsOn: [Build];` — the second occurrence of "Build".
        let hover = task_hover(src, "Build", 1);
        assert!(hover.contains("task Build"), "{hover}");
        assert!(hover.contains("Compile"), "{hover}");
    }

    fn pos_at(src: &str, byte_offset: usize) -> Position {
        let (line, col) = byte_to_lsp_pos(src, byte_offset);
        Position::new(line, col)
    }

    fn word_pos(src: &str, needle: &str, occurrence: usize) -> Position {
        let offset = src
            .match_indices(needle)
            .nth(occurrence)
            .map(|(offset, _)| offset + 1)
            .expect("hover target");
        pos_at(src, offset)
    }

    #[test]
    fn hover_type_enum_group_shows_type_declaration() {
        let src = "struct Border{ width: int; };\n";
        let symbols = resolve_src(src);
        let pos = word_pos(src, "Border", 0);
        let value = hover_type_enum_group(&symbols, src, pos, "Border").expect("type hover");
        assert!(value.contains("struct Border"), "{value}");
        assert!(value.contains("width: int"), "{value}");
    }

    #[test]
    fn hover_type_enum_group_shows_enum_declaration() {
        let src = "enum Color { Red, Green, Blue };\n";
        let symbols = resolve_src(src);
        let pos = word_pos(src, "Color", 0);
        let value = hover_type_enum_group(&symbols, src, pos, "Color").expect("enum hover");
        assert!(value.contains("enum Color"), "{value}");
        assert!(value.contains("Red, Green, Blue"), "{value}");
    }

    #[test]
    fn hover_type_enum_group_shows_enum_variant() {
        let src = "enum Color { Red, Green, Blue };\nvar c: Color = Color::Red;\n";
        let symbols = resolve_src(src);
        let pos = word_pos(src, "Red", 1);
        let value = hover_type_enum_group(&symbols, src, pos, "Red").expect("variant hover");
        assert!(value.contains("Color::Red"), "{value}");
    }

    #[test]
    fn hover_type_enum_group_shows_function_group_declaration() {
        let src = "functionGroup Handlers { function onStart() -> int { return 1; } };\n";
        let symbols = resolve_src(src);
        let pos = word_pos(src, "Handlers", 0);
        let value = hover_type_enum_group(&symbols, src, pos, "Handlers").expect("group hover");
        assert!(value.contains("functionGroup Handlers"), "{value}");
        assert!(value.contains("onStart"), "{value}");
    }

    #[test]
    fn hover_type_enum_group_shows_function_group_member() {
        let src = concat!(
            "functionGroup Handlers { function onStart() -> int { return 1; } };\n",
            "var x: int = Handlers::onStart();\n",
        );
        let symbols = resolve_src(src);
        let pos = word_pos(src, "onStart", 1);
        let value = hover_type_enum_group(&symbols, src, pos, "onStart").expect("member hover");
        assert!(value.contains("fn onStart() -> int"), "{value}");
    }

    #[test]
    fn hover_type_enum_group_returns_none_for_unrelated_word() {
        let src = "var x: int = 1;\n";
        let symbols = resolve_src(src);
        let pos = word_pos(src, "x", 0);
        assert!(hover_type_enum_group(&symbols, src, pos, "x").is_none());
    }

    #[test]
    fn hover_type_enum_group_includes_doc_comment_on_type_and_enum() {
        let src = concat!(
            "/// A border's stroke width.\n",
            "struct Border{ width: int; };\n",
            "/// Traffic light colors.\n",
            "enum Color { Red, Green, Blue };\n",
        );
        let symbols = resolve_src(src);
        let border_pos = word_pos(src, "Border", 0);
        let border =
            hover_type_enum_group(&symbols, src, border_pos, "Border").expect("type hover");
        assert!(border.contains("A border's stroke width."), "{border}");

        let color_pos = word_pos(src, "Color", 0);
        let color = hover_type_enum_group(&symbols, src, color_pos, "Color").expect("enum hover");
        assert!(color.contains("Traffic light colors."), "{color}");
    }

    #[test]
    fn format_hover_struct_includes_doc_comment() {
        let src = concat!(
            "/// A bible verser struct\n",
            "struct BibleVerses { text: string; };\n",
        );
        let symbols = resolve_src(src);
        let path = vec!["BibleVerses".to_string()];
        let struct_entry = symbols.structs.get(&path).expect("struct entry");
        let value = format_hover_struct(&symbols, &path, struct_entry, Some(src));
        assert!(value.contains("struct BibleVerses"), "{value}");
        assert!(value.contains("A bible verser struct"), "{value}");
    }

    #[test]
    fn format_hover_struct_omits_doc_comment_when_source_unknown() {
        let src = concat!(
            "/// A bible verser struct\n",
            "struct BibleVerses { text: string; };\n",
        );
        let symbols = resolve_src(src);
        let path = vec!["BibleVerses".to_string()];
        let struct_entry = symbols.structs.get(&path).expect("struct entry");
        let value = format_hover_struct(&symbols, &path, struct_entry, None);
        assert!(value.contains("struct BibleVerses"), "{value}");
        assert!(!value.contains("A bible verser struct"), "{value}");
    }

    #[test]
    fn format_hover_function_includes_doc_comment() {
        let src = concat!(
            "/// Adds two numbers.\n",
            "fn add(a: int, b: int) -> int { return a + b; };\n",
        );
        let symbols = resolve_src(src);
        let entry = symbols.functions.get("add").expect("function entry");
        let value = format_hover_function("add", entry, Some(src));
        assert!(value.contains("fn add(a: int, b: int) -> int"), "{value}");
        assert!(value.contains("Adds two numbers."), "{value}");
    }

    #[test]
    fn definition_resolves_function_group_member() {
        let src = concat!(
            "functionGroup Handlers { function onStart() -> int { return 1; } };\n",
            "var x: int = Handlers::onStart();\n",
        );
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("group_member.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let pos = word_pos(src, "onStart", 1);
        let location = definition_at(&uri, &state, pos).expect("definition");
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn definition_resolves_function_group_name() {
        let src = "functionGroup Handlers { function onStart() -> int { return 1; } };\n";
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("group_name.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let pos = word_pos(src, "Handlers", 0);
        let location = definition_at(&uri, &state, pos).expect("definition");
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn definition_resolves_enum_variant_by_jumping_to_the_enum_declaration() {
        let src = "enum Color { Red, Green, Blue };\nvar c: Color = Color::Red;\n";
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("enum_variant.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let pos = word_pos(src, "Red", 1);
        let location = definition_at(&uri, &state, pos).expect("definition");
        // No per-variant span exists in the AST — this lands on the enum
        // declaration itself (line 0), not a variant-specific location.
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn references_finds_function_group_member_same_file() {
        let src = concat!(
            "functionGroup Handlers {\n",
            "    function onStart() -> int { return 1; }\n",
            "};\n",
            "var a: int = Handlers::onStart();\n",
            "var b: int = Handlers::onStart();\n",
        );
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("group_refs.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let pos = word_pos(src, "onStart", 1);
        let location = definition_at(&uri, &state, pos).expect("definition");

        let refs = compute_references("onStart", location, src.to_string(), &HashMap::new(), false);
        assert_eq!(refs.len(), 2, "both call sites: {refs:?}");
    }

    #[test]
    fn definition_resolves_selective_import_to_its_true_source_file_and_line() {
        let dir =
            std::env::temp_dir().join(format!("spar_ls_selective_def_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base_path = dir.join("base.spar");
        std::fs::write(
            &base_path,
            "export var unrelated: int = 0;\nexport function make() -> int { return 1; };\n",
        )
        .unwrap();
        let main_src = "use mod base::{ make };\nvar value: int = make();\n";
        let main_path = dir.join("main.spar");
        std::fs::write(&main_path, main_src).unwrap();
        let main_uri = Url::from_file_path(&main_path).unwrap();

        let state = SparLanguageServer::analyze(main_src, &dir);
        let pos = word_pos(main_src, "make", 1);
        let location = definition_at(&main_uri, &state, pos).expect("definition");

        // Must land in base.spar (where `make` is really declared), on its
        // real declaration line (1) — not on the local `import { make }`
        // statement in main.spar (line 0).
        assert_eq!(location.uri, Url::from_file_path(&base_path).unwrap());
        assert_eq!(location.range.start.line, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_does_not_search_a_file_for_a_name_its_selective_import_never_requested() {
        let dir =
            std::env::temp_dir().join(format!("spar_ls_selective_refs_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base_path = dir.join("base.spar");
        std::fs::write(
            &base_path,
            "export function make() -> int { return 1; };\nexport function helper() -> int { return 2; };\n",
        )
        .unwrap();

        // `other.spar` imports `make` specifically — should be searched.
        let other_src = "use mod base::{ make };\nvar a: int = make();\n";
        let other_path = dir.join("other.spar");
        std::fs::write(&other_path, other_src).unwrap();

        // `unrelated.spar` imports `helper` (not `make`) from the same
        // base.spar, and separately declares its own unrelated local
        // `make` — its Selective import brought `helper` into scope, not
        // `make`, so its local `make` must NOT be reported as a reference
        // to base.spar's `make`.
        let unrelated_src = concat!(
            "use mod base::{ helper };\n",
            "function make() -> int { return 99; };\n",
            "var b: int = make();\n",
        );
        let unrelated_path = dir.join("unrelated.spar");
        std::fs::write(&unrelated_path, unrelated_src).unwrap();

        let state = SparLanguageServer::analyze(other_src, &dir);
        let other_uri = Url::from_file_path(&other_path).unwrap();
        let pos = word_pos(other_src, "make", 1);
        let location = definition_at(&other_uri, &state, pos).expect("definition");
        assert_eq!(location.uri, Url::from_file_path(&base_path).unwrap());

        let mut importers = HashMap::new();
        importers.insert(
            base_path.canonicalize().unwrap(),
            HashSet::from([
                other_path.canonicalize().unwrap(),
                unrelated_path.canonicalize().unwrap(),
            ]),
        );

        let defining_source = std::fs::read_to_string(&base_path).unwrap();
        let refs = compute_references("make", location, defining_source, &importers, false);
        assert_eq!(
            refs.len(),
            1,
            "only other.spar's real use, not unrelated.spar's own local make: {refs:?}"
        );
        assert_eq!(refs[0].uri, other_uri);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn span(line: u32, col: u32, start: usize, end: usize) -> Span {
        Span::new(start, end, line, col)
    }

    #[test]
    fn lex_error_produces_correct_range_and_message() {
        let err = SparError::LexError {
            message: "unexpected character '@'".to_string(),
            span: span(3, 5, 42, 43),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert_eq!(diag.range.start.line, 2, "line must be span.line - 1");
        assert_eq!(diag.range.start.character, 4, "char must be span.col - 1");
        assert_eq!(diag.message, "unexpected character '@'");
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diag.source.as_deref(), Some("spar"));
    }

    #[test]
    fn first_line_first_column_maps_to_position_zero() {
        let err = SparError::ParseError {
            message: "unexpected EOF".to_string(),
            span: span(1, 1, 0, 1),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert_eq!(diag.range.start.line, 0);
        assert_eq!(diag.range.start.character, 0);
    }

    #[test]
    fn resolve_error_with_hint_appends_hint_to_message() {
        let err = SparError::ResolveError {
            message: "undefined variable 'por'".to_string(),
            hint: Some("did you mean 'port'?".to_string()),
            span: span(2, 5, 20, 23),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert!(diag.message.contains("undefined variable 'por'"));
        assert!(diag.message.contains("did you mean 'port'?"));
    }

    #[test]
    fn resolve_error_without_hint_has_no_hint_text() {
        let err = SparError::ResolveError {
            message: "duplicate name 'port'".to_string(),
            hint: None,
            span: span(1, 1, 0, 4),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert!(!diag.message.contains("Hint:"));
    }

    #[test]
    fn type_error_with_hint_maps_range_correctly() {
        let err = SparError::TypeError {
            message: "expected int, got string".to_string(),
            hint: Some("consider using string()".to_string()),
            span: span(5, 10, 60, 65),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert_eq!(diag.range.start.line, 4);
        assert_eq!(diag.range.start.character, 9);
        assert!(diag.message.contains("consider using string()"));
    }

    #[test]
    fn eval_error_maps_as_warning() {
        let err = SparError::EvalError {
            message: "division by zero".to_string(),
            span: span(10, 20, 200, 201),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert_eq!(diag.range.start.line, 9);
        assert_eq!(diag.range.start.character, 19);
        assert_eq!(diag.severity, Some(DiagnosticSeverity::WARNING));
    }

    #[test]
    fn word_at_middle_of_identifier() {
        let src = "var port: int = 8080;";
        assert_eq!(
            word_at_position(
                src,
                Position {
                    line: 0,
                    character: 5
                }
            ),
            "port"
        );
    }

    #[test]
    fn word_at_start_of_identifier() {
        let src = "var port: int = 8080;";
        assert_eq!(
            word_at_position(
                src,
                Position {
                    line: 0,
                    character: 4
                }
            ),
            "port"
        );
    }

    #[test]
    fn word_at_operator_returns_empty() {
        let src = "var port: int = 8080;";
        assert_eq!(
            word_at_position(
                src,
                Position {
                    line: 0,
                    character: 8
                }
            ),
            ""
        );
    }

    #[test]
    fn word_on_nonexistent_line_returns_empty() {
        let src = "var port: int = 8080;";
        assert_eq!(
            word_at_position(
                src,
                Position {
                    line: 99,
                    character: 0
                }
            ),
            ""
        );
    }

    #[test]
    fn word_at_character_beyond_line_end_returns_empty() {
        let src = "var x;";
        assert_eq!(
            word_at_position(
                src,
                Position {
                    line: 0,
                    character: 100
                }
            ),
            ""
        );
    }

    // ── path_before_cursor ────────────────────────────────────────────────────

    #[test]
    fn path_detected_when_cursor_follows_double_colon() {
        let src = "var x = database::";
        assert_eq!(
            path_before_cursor(
                src,
                Position {
                    line: 0,
                    character: 18
                }
            ),
            Some(vec!["database".to_string()])
        );
    }

    #[test]
    fn path_multi_segment_detected() {
        let src = "var x = foo::bar::";
        assert_eq!(
            path_before_cursor(
                src,
                Position {
                    line: 0,
                    character: 18
                }
            ),
            Some(vec!["foo".to_string(), "bar".to_string()])
        );
    }

    #[test]
    fn path_none_when_no_double_colon_present() {
        let src = "var x = something";
        assert_eq!(
            path_before_cursor(
                src,
                Position {
                    line: 0,
                    character: 17
                }
            ),
            None
        );
    }

    #[test]
    fn path_none_when_single_colon_only() {
        let src = "var x:";
        assert_eq!(
            path_before_cursor(
                src,
                Position {
                    line: 0,
                    character: 6
                }
            ),
            None
        );
    }

    #[test]
    fn path_on_nonexistent_line_returns_none() {
        let src = "var x = database::";
        assert_eq!(
            path_before_cursor(
                src,
                Position {
                    line: 5,
                    character: 0
                }
            ),
            None
        );
    }

    // ── is_in_type_position ───────────────────────────────────────────────────

    #[test]
    fn type_position_detected_after_colon() {
        let src = "var x:";
        assert!(is_in_type_position(
            src,
            Position {
                line: 0,
                character: 6
            }
        ));
    }

    #[test]
    fn type_position_detected_after_colon_with_space() {
        let src = "var x: ";
        assert!(is_in_type_position(
            src,
            Position {
                line: 0,
                character: 7
            }
        ));
    }

    #[test]
    fn type_position_false_after_double_colon() {
        let src = "var x = Database::";
        assert!(!is_in_type_position(
            src,
            Position {
                line: 0,
                character: 18
            }
        ));
    }

    #[test]
    fn type_position_false_with_no_colon() {
        let src = "var x";
        assert!(!is_in_type_position(
            src,
            Position {
                line: 0,
                character: 5
            }
        ));
    }

    #[test]
    fn type_position_false_on_nonexistent_line() {
        let src = "var x:";
        assert!(!is_in_type_position(
            src,
            Position {
                line: 99,
                character: 0
            }
        ));
    }

    // ── lsp_pos_to_byte_offset ────────────────────────────────────────────────

    #[test]
    fn byte_offset_first_line() {
        let src = "hello\nworld";
        assert_eq!(
            lsp_pos_to_byte_offset(
                src,
                Position {
                    line: 0,
                    character: 3
                }
            ),
            3
        );
    }

    #[test]
    fn byte_offset_second_line() {
        let src = "hello\nworld";
        // "hello\n" = 6 bytes, so line 1 starts at 6
        assert_eq!(
            lsp_pos_to_byte_offset(
                src,
                Position {
                    line: 1,
                    character: 2
                }
            ),
            8
        );
    }

    // ── format_spar_type ────────────────────────────────────────────────────────

    #[test]
    fn format_type_handles_all_kltype_variants() {
        assert_eq!(format_spar_type(&SparType::Int), "int");
        assert_eq!(format_spar_type(&SparType::Float), "float");
        assert_eq!(format_spar_type(&SparType::Str), "string");
        assert_eq!(format_spar_type(&SparType::Bool), "bool");
        assert_eq!(format_spar_type(&SparType::InlineRecord), "Record");
        assert_eq!(format_spar_type(&SparType::Shell), "ShellPlan");
        assert_eq!(
            format_spar_type(&SparType::List(Box::new(SparType::Int))),
            "List<int>"
        );
        assert_eq!(
            format_spar_type(&SparType::List(Box::new(SparType::List(Box::new(
                SparType::Str
            ))))),
            "List<List<string>>"
        );
    }

    // ── spar_error_to_diagnostic hint inclusion ────────────────────────────────

    #[test]
    fn klerror_to_diagnostic_includes_hint_when_present() {
        let err = SparError::TypeError {
            message: "type mismatch".into(),
            hint: Some("try converting explicitly".into()),
            span: span(1, 1, 0, 1),
        };
        let diag = spar_error_to_diagnostic(&err);
        assert!(diag.message.contains("try converting explicitly"));
        assert_eq!(diag.severity, Some(DiagnosticSeverity::ERROR));
    }

    // ── keyword_items completeness ────────────────────────────────────────────

    #[test]
    fn keyword_items_includes_all_control_and_decl_keywords() {
        let items = keyword_items();
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        for kw in &[
            "if", "else", "for", "in", "return", "function", "var", "export", "private", "struct",
            "type", "try", "catch",
        ] {
            assert!(labels.contains(kw), "missing keyword: {kw}");
        }
    }

    // ── builtin_items ─────────────────────────────────────────────────────────

    #[test]
    fn builtin_items_has_all_five_builtins_with_signatures() {
        let items = builtin_items();
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        for name in &["env", "int", "float", "str", "bool"] {
            assert!(labels.contains(name), "missing builtin: {name}");
        }
        for item in &items {
            assert!(
                item.detail.is_some(),
                "builtin {} missing detail",
                item.label
            );
        }
    }

    // ── find_if_at_offset ─────────────────────────────────────────────────────

    #[test]
    fn find_if_detects_then_else_branch_presence() {
        let src = "function f(x: bool) -> int {\n    if x {\n        return 1;\n    } else {\n        return 0;\n    }\n};";
        let tokens = spar::lexer::Lexer::new(src).tokenize().unwrap();
        let program = spar::parser::Parser::new(tokens).parse().unwrap();
        // "if" keyword is at byte offset 29 (line 1, col 4)
        let if_offset = src.find("if x").unwrap();
        let result = find_if_at_offset(&program, if_offset);
        assert_eq!(result, Some(true), "should detect else branch");
    }

    #[test]
    fn find_if_detects_then_only_no_else() {
        let src =
            "function f(x: bool) -> int {\n    if x {\n        return 1;\n    }\n    return 0;\n};";
        let tokens = spar::lexer::Lexer::new(src).tokenize().unwrap();
        let program = spar::parser::Parser::new(tokens).parse().unwrap();
        let if_offset = src.find("if x").unwrap();
        let result = find_if_at_offset(&program, if_offset);
        assert_eq!(result, Some(false), "should detect no else branch");
    }

    // ── four-segment path produces zero diagnostics ───────────────────────────

    #[test]
    fn four_segment_namespace_path_produces_no_diagnostics() {
        // Unified structs are types, not static namespaces — a top-level
        // struct declaration must be instantiated before its fields can be
        // accessed, unlike the old `[Section]` model this test predates. The
        // leaf of a nested `Record` is itself dynamically typed, so `x` is
        // typed `Record`, not `int` (which would need a `.asInt()` bridge —
        // avoided here since that's a method call, and this lightweight
        // `analyze()` path flags method calls as needing the compiled
        // runtime, which isn't what this test is checking).
        let src = "struct A {\n    b: Record = {\n        c: {\n            d: {\n                e: 1;\n            };\n        };\n    };\n};\nvar a: A = A();\nvar x: Record = a.b.c.d.e;";
        let state = SparLanguageServer::analyze(src, std::path::Path::new("."));
        let diags = state.diagnostics();
        assert!(
            diags.is_empty(),
            "expected no diagnostics for 4-segment path, got: {:?}",
            diags.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
    }

    // ── formatting helpers ────────────────────────────────────────────────────

    #[test]
    fn build_version_exposes_intelligence_core_identity() {
        let version = spar_ls_version();
        assert!(
            version.contains(concat!("spar-ls ", env!("CARGO_PKG_VERSION"))),
            "{version}"
        );
        assert!(version.contains("intelligence-core-v6"), "{version}");
    }

    #[test]
    fn cli_mode_accepts_stdio_for_editor_clients() {
        assert_eq!(
            startup_mode_from_args(["--stdio"]).unwrap(),
            StartupMode::Serve
        );
    }

    #[test]
    fn cli_mode_exposes_formatter_probe() {
        assert_eq!(
            startup_mode_from_args(["--format-file", "/tmp/config.spar"]).unwrap(),
            StartupMode::FormatFile(PathBuf::from("/tmp/config.spar"))
        );
    }

    #[test]
    fn formatter_probe_and_lsp_use_same_safe_formatter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.spar");
        let source = "struct Config { prompt: Record = { enabled: true; path: { enabled: true; maxWidth: 512; }; }; };";
        std::fs::write(&path, source).unwrap();

        let from_probe = format_file_for_probe(&path).unwrap();
        let from_lsp = format_document_source(source).unwrap();

        assert_eq!(from_probe, from_lsp);
        assert!(from_probe.contains("prompt: Record = {\n"), "{from_probe}");
        // The inner block is short enough that the canonical formatter (`spar
        // fmt`) keeps it on one line — matches `spar fmt`'s own output for
        // the same source, confirmed directly.
        assert!(
            from_probe.contains("path: { enabled: true; maxWidth: 512; };"),
            "{from_probe}"
        );
    }

    #[test]
    fn formatting_returns_none_for_unparseable_source() {
        let src = "this is not valid spar {{{";
        // Simulate what formatting() does internally: try parse, expect None on failure.
        let tokens_result = spar::lexer::Lexer::new(src).tokenize();
        let parse_ok = tokens_result
            .ok()
            .and_then(|t| spar::parser::Parser::new(t).parse().ok())
            .is_some();
        assert!(!parse_ok, "unparseable source must not produce a program");
    }

    #[test]
    fn lsp_formatter_preserves_nested_boolean_values() {
        let source = "var config: Record = { python: { enabled: true; }; kids: true; };";

        let formatted = format_document_source(source).expect("safe LSP formatting");

        assert!(
            formatted.contains("python: { enabled: true; };"),
            "{formatted}"
        );
        assert!(formatted.contains("kids: true;"), "{formatted}");
    }

    #[test]
    fn lsp_formatter_preserves_shell_environment_prefixes() {
        let source = concat!(
            "function main() -> __shell {\n",
            "    return __shell {\n",
            "        RUST_LOG=debug cargo check;\n",
            "    };\n",
            "};\n",
        );

        let formatted = format_document_source(source).expect("safe LSP formatting");

        assert!(
            formatted.contains("RUST_LOG=debug cargo check;"),
            "{formatted}"
        );
    }

    #[test]
    fn lsp_formatter_uses_readable_config_layout() {
        let source = concat!(
            "use mod functions::{greet, build, showFile, rsBinInstall, zipOccLang};\n",
            "struct Config {\n",
            "    aliases: List<Record> = [{ name: \"gs\"; command: [\"git\", \"status\"]; }];\n",
            "    prompt: Record = { enabled: true; path: { enabled: true; parentLength: 64; maxLastLength: 96; maxWidth: 512; }; git: { enabled: true; showBranch: true; showStaged: true; }; };\n",
            "};\n",
        );

        let formatted = format_document_source(source).expect("safe LSP formatting");

        assert!(
            formatted.contains("use mod functions::{\n    greet,"),
            "{formatted}"
        );
        assert!(
            formatted.contains("aliases: List<Record> = [\n        {\n"),
            "{formatted}"
        );
        assert!(formatted.contains("path: {\n"), "{formatted}");
        assert_eq!(format_document_source(&formatted).unwrap(), formatted);
    }

    #[test]
    fn lsp_formatter_returns_none_when_safe_formatter_rejects_source() {
        assert!(format_document_source("this is not valid spar {{{").is_none());
    }

    #[test]
    fn end_of_document_position_single_line() {
        assert_eq!(
            document_end_position("var x: int = 1;"),
            Position {
                line: 0,
                character: 15
            }
        );
    }

    #[test]
    fn end_of_document_position_with_trailing_newline() {
        assert_eq!(
            document_end_position("var x: int = 1;\n"),
            Position {
                line: 1,
                character: 0
            }
        );
    }

    #[test]
    fn end_of_document_position_uses_utf16_for_unicode() {
        let source = "var x: string = \"😀\";";
        assert!(format_document_source(source).is_some());
        assert_eq!(
            document_end_position(source),
            Position {
                line: 0,
                character: 21
            }
        );
    }

    #[test]
    fn formatting_produces_expected_text_edit() {
        let messy = "var   x:int=1;";
        let formatted = format_document_source(messy).expect("safe LSP formatting");

        assert_eq!(
            formatted, "var x: int = 1;\n",
            "LSP formatting must use the safe Spar source formatter"
        );
    }

    // ── semantic token helpers ────────────────────────────────────────────────

    struct DecodedToken {
        line: u32,
        start_char: u32,
        length: u32,
        token_type: u32,
    }

    fn decode_semantic_tokens(src: &str) -> Vec<DecodedToken> {
        let tokens = spar::lexer::Lexer::new(src).tokenize().unwrap();
        let program = spar::parser::Parser::new(tokens).parse().unwrap();
        let mut raw: Vec<RawToken> = Vec::new();
        collect_tokens_from_program(&program, src, &mut raw);
        raw.sort_by_key(|t| (t.line, t.start_char));
        // RawToken has absolute positions — no delta decoding needed here.
        raw.iter()
            .map(|t| DecodedToken {
                line: t.line,
                start_char: t.start_char,
                length: t.length,
                token_type: t.token_type,
            })
            .collect()
    }

    fn find_tok<'a>(tokens: &'a [DecodedToken], text: &str, src: &str) -> Option<&'a DecodedToken> {
        let lines: Vec<&str> = src.lines().collect();
        tokens.iter().find(|t| {
            let ln = t.line as usize;
            if ln >= lines.len() {
                return false;
            }
            let line = lines[ln];
            let start = t.start_char as usize;
            let end = start + t.length as usize;
            if start > line.len() || end > line.len() {
                return false;
            }
            &line[start..end] == text
        })
    }

    #[test]
    fn semantic_tokens_var_decl_classified_as_variable_with_declaration_modifier() {
        let src = "var myVar: int = 5;";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "myVar", src).expect("myVar not found");
        assert_eq!(tok.token_type, TT_VARIABLE);
        // modifiers are not in DecodedToken above; just verify position/type
    }

    #[test]
    fn semantic_tokens_function_decl_classified_as_function() {
        let src = "function pickPort(debug: bool) -> int { return 9000; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "pickPort", src).expect("pickPort not found");
        assert_eq!(tok.token_type, TT_FUNCTION);
    }

    #[test]
    fn semantic_tokens_task_name_uses_registered_task_type() {
        let src = "task Deploy { run { echo deploy; }; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "Deploy", src).expect("Deploy not found");
        assert_eq!(tok.token_type, TT_TASK);
        assert_eq!(
            TOKEN_TYPES[TT_TASK as usize],
            SemanticTokenType::new("task")
        );
        assert_eq!(TOKEN_TYPES[TT_KEYWORD as usize], SemanticTokenType::KEYWORD);
    }

    #[test]
    fn semantic_tokens_task_fields_and_interpolations_are_classified() {
        let src = concat!(
            "task Deploy(environment: string) {\n",
            "    description: \"Deploy\";\n",
            "    dependsOn: [];\n",
            "    env: { TARGET: \"prod\"; };\n",
            "    run bash { echo ${environment}; };\n",
            "};\n",
        );
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "description", src).unwrap().token_type,
            TT_TASK_FIELD
        );
        assert_eq!(
            find_tok(&tokens, "dependsOn", src).unwrap().token_type,
            TT_TASK_FIELD
        );
        assert_eq!(
            find_tok(&tokens, "env", src).unwrap().token_type,
            TT_TASK_FIELD
        );
        assert_eq!(
            find_tok(&tokens, "TARGET", src).unwrap().token_type,
            TT_PROPERTY
        );
        assert!(tokens.iter().any(|token| {
            token.token_type == TT_PARAMETER
                && src.lines().nth(token.line as usize).is_some_and(|line| {
                    let start = token.start_char as usize;
                    let end = start + token.length as usize;
                    line.get(start..end) == Some("environment")
                })
        }));
        assert_eq!(
            find_tok(&tokens, "run", src).unwrap().token_type,
            TT_TASK_FIELD
        );
        assert!(find_tok(&tokens, "echo", src).is_none());
    }

    #[test]
    fn run_header_shell_and_os_words_are_keyword_tokens() {
        let src = "task T {\n    run bash windows { true; };\n    run linux { echo hi; };\n};\n";
        let tokens = decode_semantic_tokens(src);
        for word in ["bash", "windows", "linux"] {
            assert_eq!(
                find_tok(&tokens, word, src).unwrap().token_type,
                TT_KEYWORD,
                "{word}"
            );
        }
        assert_eq!(
            find_tok(&tokens, "run", src).unwrap().token_type,
            TT_TASK_FIELD
        );
    }

    #[test]
    fn hover_on_run_header_words_explains_them() {
        let src = "task T {\n    run bash windows { true; };\n    run linux { echo hi; };\n};\n";
        assert!(task_hover(src, "bash", 0).contains("bash -c"));
        assert!(task_hover(src, "windows", 0).contains("only runs on windows"));
        assert!(task_hover(src, "linux", 0).contains("fallback"));
    }

    #[test]
    fn semantic_tokens_native_run_body_classifies_params_and_command_words() {
        let src = concat!(
            "task Deploy(environment: string) {\n",
            "    run { echo ${environment}; };\n",
            "};\n",
        );
        let tokens = decode_semantic_tokens(src);
        assert!(tokens.iter().any(|token| {
            token.token_type == TT_PARAMETER
                && src.lines().nth(token.line as usize).is_some_and(|line| {
                    let start = token.start_char as usize;
                    let end = start + token.length as usize;
                    line.get(start..end) == Some("environment")
                })
        }));
        assert!(
            find_tok(&tokens, "echo", src).is_some(),
            "native run bodies get the same command highlighting as __shell {{}} blocks"
        );
    }

    #[test]
    fn semantic_tokens_function_call_site_classified_as_function() {
        let src = "function f(x: int) -> int { return x; };\nvar y: int = f(x: 1);";
        let tokens = decode_semantic_tokens(src);
        let fn_toks: Vec<_> = tokens
            .iter()
            .filter(|t| t.token_type == TT_FUNCTION)
            .collect();
        assert!(
            fn_toks.len() >= 2,
            "expected decl + call site, got {}",
            fn_toks.len()
        );
    }

    #[test]
    fn semantic_tokens_struct_name_classified_as_struct() {
        let src = "struct Server { host: string = \"x\"; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "Server", src).expect("Server not found");
        assert_eq!(tok.token_type, TT_TYPE);
    }

    #[test]
    fn semantic_tokens_struct_field_classified_as_property() {
        let src = "struct Server { host: string = \"x\"; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "host", src).expect("host not found");
        assert_eq!(tok.token_type, TT_PROPERTY);
    }

    #[test]
    fn semantic_tokens_param_classified_as_parameter() {
        let src = "function f(myParam: int) -> int { return myParam; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "myParam", src).expect("myParam not found");
        assert_eq!(tok.token_type, TT_PARAMETER);
    }

    #[test]
    fn semantic_tokens_variable_reference_in_body_classified_as_variable() {
        let src = "var x: int = 1;\nvar y: int = x;";
        let tokens = decode_semantic_tokens(src);
        let var_toks: Vec<_> = tokens
            .iter()
            .filter(|t| t.token_type == TT_VARIABLE)
            .collect();
        assert!(
            var_toks.len() >= 2,
            "expected x decl + x ref, got {}",
            var_toks.len()
        );
    }

    #[test]
    fn semantic_tokens_type_decl_name_classified_as_type() {
        let src = "struct PostgresType{ image: string; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "PostgresType", src).expect("PostgresType not found");
        assert_eq!(tok.token_type, TT_TYPE);
    }

    #[test]
    fn semantic_tokens_named_type_field_reference_classified_as_type() {
        let src = "struct Border{ width: int; };\nstruct Decoration { border: Border; };";
        let tokens = decode_semantic_tokens(src);
        let lines: Vec<&str> = src.lines().collect();
        let border_type_toks = tokens
            .iter()
            .filter(|t| {
                let ln = t.line as usize;
                if ln >= lines.len() {
                    return false;
                }
                let line = lines[ln];
                let start = t.start_char as usize;
                let end = start + t.length as usize;
                end <= line.len() && &line[start..end] == "Border" && t.token_type == TT_TYPE
            })
            .count();
        // One for the `Border` type declaration, one for the `border: Border;` reference.
        assert_eq!(
            border_type_toks, 2,
            "expected both the Border declaration and its reference to be TT_TYPE"
        );
    }

    #[test]
    fn semantic_tokens_struct_type_binding_classified_as_type() {
        let src = "struct Human { name: string; };\nstruct Man { name: string = \"John\"; };";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "Human", src).filter(|t| t.token_type == TT_TYPE);
        assert!(
            tok.is_some(),
            "expected the `: Human` struct binding to be classified as a type"
        );
    }

    #[test]
    fn semantic_tokens_named_var_and_struct_field_types_classified_as_type() {
        let src = concat!(
            "struct HyprlandEnvironmentType{ name: string; };\n",
            "var environment: HyprlandEnvironmentType;\n",
            "struct Config { environment: HyprlandEnvironmentType; };\n",
        );
        let tokens = decode_semantic_tokens(src);
        let lines: Vec<&str> = src.lines().collect();
        let references = tokens
            .iter()
            .filter(|token| {
                let line = lines[token.line as usize];
                let start = token.start_char as usize;
                let end = start + token.length as usize;
                line.get(start..end) == Some("HyprlandEnvironmentType")
                    && token.token_type == TT_TYPE
            })
            .count();

        assert_eq!(
            references, 3,
            "expected declaration plus both type references"
        );
    }

    #[test]
    fn semantic_tokens_enum_and_function_group_value_qualifiers_keep_their_kinds() {
        let src = concat!(
            "enum LbAlgorithm { LeastConn };\n",
            "struct Balancer{ algorithm: LbAlgorithm; };\n",
            "functionGroup EdgeInsect {\n",
            "    function only() -> [int] { return [1]; }\n",
            "};\n",
            "var algorithm: LbAlgorithm = LbAlgorithm::LeastConn;\n",
            "var padding: [int] = EdgeInsect::only();\n",
        );
        let tokens = decode_semantic_tokens(src);
        let lines: Vec<&str> = src.lines().collect();
        let count = |name: &str, token_type: u32| {
            tokens
                .iter()
                .filter(|token| {
                    let line = lines[token.line as usize];
                    let start = token.start_char as usize;
                    let end = start + token.length as usize;
                    line.get(start..end) == Some(name) && token.token_type == token_type
                })
                .count()
        };

        assert_eq!(count("LbAlgorithm", TT_ENUM), 4);
        assert_eq!(count("EdgeInsect", TT_FUNCTION_GROUP), 2);
        assert_ne!(TT_ENUM, TT_TYPE);
        assert_ne!(TT_FUNCTION_GROUP, TT_ENUM);
    }

    #[test]
    fn semantic_tokens_selectively_imported_names_classified_by_real_kind() {
        // The user's actual ask: "even in the import system" — a
        // selectively-imported name should get its real semantic color,
        // not fall through as plain text. After expand_imports splices
        // the requested names in, they're ordinary Type/Struct
        // declarations positioned at their own spot in the import braces
        // (see spar's retag_top_level_span), so they get colored exactly
        // like a locally-declared type/struct would.
        use std::fs;
        let dir =
            std::env::temp_dir().join(format!("spar_ls_import_tok_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("shared.spar"),
            "export struct PostgresType{ image: string; };\nexport struct Colors { red: string = \"#f00\"; };\n",
        )
        .unwrap();
        let src = "use mod shared::{ PostgresType, Colors };\n";
        let tokens = spar::lexer::Lexer::new(src).tokenize().unwrap();
        let mut program = spar::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = spar::loader::ImportLoader::new(&dir);
        spar::loader::expand_imports(&mut program, &mut loader).expect("expand must succeed");

        let mut raw: Vec<RawToken> = Vec::new();
        collect_tokens_from_program(&program, src, &mut raw);
        raw.sort_by_key(|t| (t.line, t.start_char));

        assert!(
            raw.iter().any(|t| t.token_type == TT_TYPE),
            "expected the imported PostgresType to get a TT_TYPE token"
        );
        assert!(
            raw.iter().filter(|t| t.token_type == TT_TYPE).count() >= 2,
            "expected the imported Colors struct to get a TT_STRUCT token"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semantic_tokens_selective_import_type_enum_and_function_group_are_distinct() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!(
            "spar_ls_import_kind_tok_test_{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("other.spar"),
            concat!(
                "export struct ImportedType{ value: string; };\n",
                "export enum ImportedEnum { First };\n",
                "functionGroup ImportedGroup {\n",
                "    function make() -> int { return 1; }\n",
                "};\n",
            ),
        )
        .unwrap();
        let src = concat!(
            "use mod other::{ ImportedType, ImportedEnum, ImportedGroup };\n",
            "var value: ImportedType = ImportedType(value: \"x\");\n",
            "var choice = ImportedEnum::First;\n",
            "var result = ImportedGroup::make();\n",
        );
        let state = SparLanguageServer::analyze(src, &dir);
        assert!(
            state.errors.is_empty(),
            "analysis errors: {:?}",
            state.errors
        );
        let program = state.ast.as_ref().expect("expanded program");
        let mut raw = Vec::new();
        collect_tokens_from_program(program, src, &mut raw);
        raw.sort_by_key(|token| (token.line, token.start_char));
        let decoded = raw
            .iter()
            .map(|token| DecodedToken {
                line: token.line,
                start_char: token.start_char,
                length: token.length,
                token_type: token.token_type,
            })
            .collect::<Vec<_>>();

        assert_eq!(
            find_tok(&decoded, "ImportedType", src).unwrap().token_type,
            TT_TYPE
        );
        assert_eq!(
            find_tok(&decoded, "ImportedEnum", src).unwrap().token_type,
            TT_ENUM
        );
        assert_eq!(
            find_tok(&decoded, "ImportedGroup", src).unwrap().token_type,
            TT_FUNCTION_GROUP
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semantic_tokens_keywords_and_builtin_types_are_distinct() {
        let src = concat!(
            "export struct App { port: int = 8080; };\n",
            "function main() -> void { try {} catch err {} };",
        );
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "export", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "struct", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "try", src).unwrap().token_type,
            TT_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "catch", src).unwrap().token_type,
            TT_KEYWORD
        );
        assert_eq!(find_tok(&tokens, "int", src).unwrap().token_type, TT_TYPE);
    }

    #[test]
    fn semantic_tokens_and_formatter_support_async_await() {
        let src = "async function value() -> int { return 1; }; async function main() -> int { return await value(); };";
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "async", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "await", src).unwrap().token_type,
            TT_KEYWORD
        );

        let parsed = spar::parser::Parser::new(spar::lexer::Lexer::new(src).tokenize().unwrap())
            .parse()
            .unwrap();
        let formatted =
            spar::formatter::format_program(&parsed, &spar::formatter::FormatConfig::default());
        assert!(formatted.contains("async fn main() -> int"));
        assert!(formatted.contains("return await value();"));
    }

    #[test]
    fn diagnostics_reuse_core_await_context_rule() {
        let source = "async function value() -> int { return 1; }; function main() -> int { return await value(); };";
        let tokens = spar::lexer::Lexer::new(source).tokenize().unwrap();
        let program = spar::parser::Parser::new(tokens).parse().unwrap();
        let state = analyze_single_file(source, program, Vec::new());
        assert!(state.diagnostics().iter().any(|diagnostic| diagnostic
            .message
            .contains("only valid inside an async function")));
    }

    #[test]
    fn semantic_tokens_classify_shell_syntax_and_type() {
        let src = concat!(
            "function plan() -> __shell { return __shell { echo hi; }; };\n",
            "function run() -> int { var r: ExecResult = exec __shell { true; }; return r.exitCode; };\n",
        );
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "__shell", src).unwrap().token_type,
            TT_TYPE
        );
        assert_eq!(
            find_tok(&tokens, "exec", src).unwrap().token_type,
            TT_KEYWORD
        );
        let block_shell = tokens
            .iter()
            .find(|token| {
                token.line == 1 && {
                    let line = src.lines().nth(1).unwrap();
                    let start = token.start_char as usize;
                    let end = start + token.length as usize;
                    line.get(start..end) == Some("__shell")
                }
            })
            .expect("shell block keyword not found");
        assert_eq!(block_shell.token_type, TT_KEYWORD);
    }

    #[test]
    fn keyword_completion_omits_command_and_shell() {
        let labels: Vec<String> = keyword_items().into_iter().map(|item| item.label).collect();
        for word in ["command", "shell", "__shell"] {
            assert!(!labels.iter().any(|label| label == word), "{word} offered");
        }
    }

    #[test]
    fn tilde_marker_is_a_keyword_and_command_words_are_not() {
        let src = "function f() -> int { ~ echo hi; return 0; };\n";
        let tokens = decode_semantic_tokens(src);
        assert_eq!(find_tok(&tokens, "~", src).unwrap().token_type, TT_KEYWORD);
        let echo = find_tok(&tokens, "echo", src).expect("echo token");
        assert_ne!(echo.token_type, TT_KEYWORD);
    }

    #[test]
    fn command_identifier_is_not_a_keyword() {
        let src = "struct Tool { command: string = \"x\"; };\nfunction command(name: string) -> string { return name; };\nvar out: string = command(name: \"x\");\n";
        let tokens = decode_semantic_tokens(src);
        for token in tokens.iter().filter(|t| {
            let line = src.lines().nth(t.line as usize).unwrap_or("");
            let start = t.start_char as usize;
            line.get(start..start + t.length as usize) == Some("command")
        }) {
            assert_ne!(token.token_type, TT_KEYWORD);
        }
    }

    #[test]
    fn definition_resolves_local_global_reference() {
        let src = "var answer: int = 42;\nvar copy: int = answer;\n";
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("definition_local.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let location = definition_at(&uri, &state, Position::new(1, 18)).expect("definition");
        assert_eq!(location.uri, uri);
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn definition_resolves_imported_function_cross_file() {
        let dir = std::env::temp_dir().join(format!("spar_ls_definition_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let imported_path = dir.join("base.spar");
        std::fs::write(
            &imported_path,
            "export function make() -> int { return 1; };\n",
        )
        .unwrap();
        let src = "use mod base;\nvar value: int = base::make();\n";
        let uri = Url::from_file_path(dir.join("main.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let location = definition_at(&uri, &state, Position::new(1, 24)).expect("definition");
        assert_eq!(location.uri, Url::from_file_path(&imported_path).unwrap());
        assert_eq!(location.range.start.line, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_finds_same_file_uses_and_optionally_the_declaration() {
        let src = "var answer: int = 42;\nvar copy: int = answer;\nvar other: int = answer;\n";
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("references_local.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        let location = definition_at(&uri, &state, Position::new(1, 18)).expect("definition");

        let without_decl = compute_references(
            "answer",
            location.clone(),
            src.to_string(),
            &HashMap::new(),
            false,
        );
        assert_eq!(without_decl.len(), 2, "the two uses, not the declaration");
        assert!(without_decl.iter().all(|l| l.range.start.line != 0));

        let with_decl =
            compute_references("answer", location, src.to_string(), &HashMap::new(), true);
        assert_eq!(with_decl.len(), 3, "two uses plus the declaration");
        assert!(with_decl.iter().any(|l| l.range.start.line == 0));
    }

    #[test]
    fn references_finds_cross_file_uses_through_an_aliased_import() {
        let dir = std::env::temp_dir().join(format!("spar_ls_references_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base_path = dir.join("base.spar");
        std::fs::write(&base_path, "export function make() -> int { return 1; };\n").unwrap();
        let main_src = "use mod base;\nvar value: int = base::make();\n";
        let main_path = dir.join("main.spar");
        std::fs::write(&main_path, main_src).unwrap();
        let main_uri = Url::from_file_path(&main_path).unwrap();

        let state = SparLanguageServer::analyze(main_src, &dir);
        let location = definition_at(&main_uri, &state, Position::new(1, 24)).expect("definition");
        assert_eq!(location.uri, Url::from_file_path(&base_path).unwrap());

        let mut importers = HashMap::new();
        importers.insert(
            base_path.canonicalize().unwrap(),
            HashSet::from([main_path.canonicalize().unwrap()]),
        );

        let refs = compute_references(
            "make",
            location,
            "export function make() -> int { return 1; };\n".to_string(),
            &importers,
            false,
        );
        assert_eq!(refs.len(), 1, "the one cross-file use in main.spar");
        assert_eq!(refs[0].uri, main_uri);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_finds_task_dependson_reference() {
        let src = concat!(
            "task Build {\n",
            "    run { echo build; };\n",
            "};\n",
            "task Test {\n",
            "    dependsOn: [Build];\n",
            "    run { echo test; };\n",
            "};\n",
        );
        let dir = std::env::temp_dir();
        let uri = Url::from_file_path(dir.join("references_task.spar")).unwrap();
        let state = SparLanguageServer::analyze(src, &dir);
        // Position on `Build` in `task Build {`.
        let location = definition_at(&uri, &state, Position::new(0, 7)).expect("definition");

        let refs = compute_references("Build", location, src.to_string(), &HashMap::new(), false);
        assert_eq!(refs.len(), 1, "the dependsOn reference");
        assert_eq!(refs[0].range.start.line, 4);
    }

    #[test]
    fn references_include_task_dependency_argument_expressions() {
        let source = "task Child(value: string) { run { echo child; }; };\n\
                      task Root(value: string) { dependsOn: [Child(value: value)]; run { echo root; }; };";
        let tokens = Lexer::new(source).tokenize().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        let mut references = Vec::new();
        collect_program_refs(&program, RefTarget::Bare("value"), &mut references);
        assert_eq!(references.len(), 1);
        assert_eq!(&source[references[0].start..references[0].end], "value");
    }

    #[test]
    fn semantic_tokens_classify_attribute_and_schema_keyword() {
        let src = "#![LoadEnv]\nstruct A { x: int = 1; };\n";
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "LoadEnv", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
        let schema_src = "schema Server { host: string; };\n";
        let schema_tokens = decode_semantic_tokens(schema_src);
        assert_eq!(
            find_tok(&schema_tokens, "schema", schema_src)
                .unwrap()
                .token_type,
            TT_DECLARATION_KEYWORD
        );
    }

    #[test]
    fn semantic_tokens_schema_struct_name_classified_as_type() {
        let src = "schema Container { x: Option<string>; };\n";
        let tokens = decode_semantic_tokens(src);
        let tok = find_tok(&tokens, "Container", src).expect("Container not found");
        assert_eq!(tok.token_type, TT_TYPE);
    }

    fn resolve_src(src: &str) -> SymbolTable {
        let tokens = Lexer::new(src).tokenize().expect("lex");
        let prog = Parser::new(tokens).parse().expect("parse");
        Resolver::new().resolve(&prog, &[]).expect("resolve")
    }

    /// Regression, modeled on a real-world repro (`base.spar` selectively
    /// importing `get` from `std/http`, whose body calls the module-private
    /// `request` helper): a selective import's requested function can call a
    /// private helper in its own module. That helper travels with it into
    /// the importing file's own compiled `SymbolTable` under its
    /// `loader_scope::isolate` mangled name (`sparModule<hash>Helper`) since
    /// it was never itself requested — see `splice_selective`'s "Functions
    /// the spliced body calls travel with it" step. That mangled name must
    /// never reach a user-facing completion list — see
    /// `is_internal_dependency_name`.
    #[test]
    fn function_completion_items_excludes_leaked_import_dependency_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("net.spar"),
            concat!(
                "fn helper(x: int) -> int { return x + 1; };\n",
                "export fn publicFn(x: int) -> int { return helper(x: x); };\n",
            ),
        )
        .unwrap();
        let main_path = dir.path().join("main.spar");
        let source = "use mod net::{ publicFn };\nvar result: int = publicFn(x: 1);\n";
        let state = SparLanguageServer::analyze_path(source, &main_path);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        let symbols = state.effective_symbols().expect("symbols");
        assert!(
            symbols
                .functions
                .keys()
                .any(|name| is_internal_dependency_name(name)),
            "expected this fixture to still exercise a leaked dependency name; \
             functions: {:?}",
            symbols.functions.keys().collect::<Vec<_>>()
        );
        let items = function_completion_items(&symbols.functions, false);
        assert!(
            items
                .iter()
                .all(|item| !is_internal_dependency_name(&item.label)),
            "{:?}",
            items.iter().map(|item| &item.label).collect::<Vec<_>>()
        );
        assert!(
            items.iter().any(|item| item.label == "publicFn"),
            "{:?}",
            items
        );
    }

    #[test]
    fn is_internal_dependency_name_matches_isolate_prefixes() {
        assert!(is_internal_dependency_name(
            "sparModulee235b8b90a693d83Request"
        ));
        assert!(is_internal_dependency_name(
            "SparModulee235b8b90a693d83HttpClient"
        ));
        assert!(!is_internal_dependency_name("get"));
        assert!(!is_internal_dependency_name("HttpResponse"));
    }

    #[test]
    fn struct_double_colon_completion_resolves_registered_fields() {
        let src = "struct MainCont {\n    padding: int = 1;\n    margin: int = 2;\n};\n";
        let symbols = resolve_src(src);
        let path = vec!["MainCont".to_string()];
        let struct_entry = symbols
            .structs
            .get(&path)
            .expect("MainCont struct must be registered");
        let items = struct_field_completions(&symbols, &path, struct_entry, true);
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|item| item.label == "padding"));
        assert!(items.iter().any(|item| item.label == "margin"));
    }

    #[test]
    fn resolve_field_type_display_resolves_top_level_inferred_field() {
        let src = "struct Man { name: string = \"John\"; age: int = 29; };";
        let symbols = resolve_src(src);
        let path = vec!["Man".to_string()];
        assert_eq!(
            resolve_field_type_display(&symbols, &path, "name"),
            "string"
        );
        assert_eq!(resolve_field_type_display(&symbols, &path, "age"), "int");
    }

    #[test]
    fn resolve_field_type_display_resolves_nested_inferred_field() {
        let src = "struct EnvironmentType { nodeEnv: string; port: string; }; struct Api { environment: EnvironmentType = EnvironmentType(nodeEnv: \"production\", port: \"3000\"); };";
        let symbols = resolve_src(src);
        let path = vec!["Api".to_string(), "environment".to_string()];
        assert_eq!(
            resolve_field_type_display(&symbols, &path, "nodeEnv"),
            "string"
        );
        assert_eq!(
            resolve_field_type_display(&symbols, &path, "port"),
            "string"
        );
    }

    #[test]
    fn resolve_field_type_display_named_shape_shows_type_name() {
        let src =
            "struct Border { width: int; }; struct Style { border: Border = Border(width: 2); };";
        let symbols = resolve_src(src);
        let path = vec!["Style".to_string()];
        assert_eq!(
            resolve_field_type_display(&symbols, &path, "border"),
            "Border"
        );
    }

    #[test]
    fn phase0_keywords_are_completed() {
        let labels: Vec<String> = keyword_items().into_iter().map(|item| item.label).collect();
        for keyword in ["mut", "break", "continue", "while", "loop", "const"] {
            assert!(
                labels.iter().any(|label| label == keyword),
                "missing {keyword}"
            );
        }
    }

    #[test]
    fn phase0_scripting_words_receive_semantic_tokens() {
        let src = concat!(
            "function main() -> void {\n",
            "    var mut count: int = 0;\n",
            "    for (index, value) in [1] { count = index + value; break; }\n",
            "    return;\n",
            "};\n",
        );
        let tokens = decode_semantic_tokens(src);
        assert_eq!(find_tok(&tokens, "void", src).unwrap().token_type, TT_TYPE);
        assert_eq!(
            find_tok(&tokens, "mut", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "index", src).unwrap().token_type,
            TT_VARIABLE
        );
    }

    #[test]
    fn while_and_loop_keywords_and_conditions_receive_semantic_tokens() {
        let src = concat!(
            "function main() -> int {\n",
            "    var mut count: int = 0;\n",
            "    while count < 3 { count = count + 1; }\n",
            "    loop { break; }\n",
            "    return count;\n",
            "};\n",
        );
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "while", src).unwrap().token_type,
            TT_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "loop", src).unwrap().token_type,
            TT_KEYWORD
        );
        // the condition's `count` is a variable reference, not left untokenised
        let line2: Vec<_> = tokens.iter().filter(|t| t.line == 2).collect();
        assert!(
            line2.iter().any(|t| t.token_type == TT_VARIABLE),
            "no variable token on the while line"
        );
    }

    #[test]
    fn config_command_field_and_contextual_shell_names_have_no_diagnostics() {
        // Struct type bindings (`struct X: Y { field = value; };`) were
        // removed — construct directly via `Name(field: value)` instead.
        let src = r#"
struct AliasConfig {
    name: string;
    command: List<string>;
};
struct Tool {
    command: string;
    exec: string;
    shell: string;
};
var command: string = "run";
var exec: string = command;
var shell: string = exec;
var alias: AliasConfig = AliasConfig(name: "ll", command: ["eza", "--icons"]);
var tool: Tool = Tool(command: command, exec: exec, shell: shell);
"#;
        let state = SparLanguageServer::analyze(src, std::path::Path::new("."));
        assert!(
            state.diagnostics().is_empty(),
            "contextual command/exec/shell names must not be LSP errors: {:?}",
            state.diagnostics()
        );
    }

    #[test]
    fn analyzes_native_shell_with_nested_loops_if_and_command_substitution() {
        let src = r#"function main() -> __shell {
    var files: List<string> = ["one", "two"];
    return __shell {
        var mut count: int = 0;
        for outer in files {
            for file in files {
                if file == "one" {
                    var label: string = $(printf "%s" "${file}");
                    echo "${outer}:${label}";
                    count += 1;
                } else {
                    echo "${file}";
                }
            }
        }
        echo "${count}";
    };
};
"#;

        let state = SparLanguageServer::analyze(src, std::path::Path::new("."));
        assert!(
            state.diagnostics().is_empty(),
            "unexpected diagnostics: {:?}",
            state
                .diagnostics()
                .iter()
                .map(|diagnostic| &diagnostic.message)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn lsp_discovers_package_lock_for_project_sources() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(temp.path().join("SparManifest.spar"), "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; };").unwrap();
        spar::package::Lockfile::default()
            .write_atomically(&temp.path().join("SparLock.spar"))
            .unwrap();
        let options = SparLanguageServer::compile_options(&src);
        assert!(options.locator.is_some());
    }

    #[test]
    fn lsp_analysis_preloads_manifest_schema_from_document_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("SparManifest.spar");
        let state = SparLanguageServer::analyze_path(
            concat!(
                "var sparConfig: Record = {\n",
                "    version: \"1.0.0\";\n",
                "    kind: \"application\";\n",
                "};\n",
            ),
            &path,
        );
        let errors = state
            .errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(errors.contains("missing required field 'name'"), "{errors}");
        assert!(
            !errors.contains("undefined type: `SparPackage`"),
            "{errors}"
        );
    }

    #[test]
    fn native_interface_resolves_opaque_types_without_loading_binary() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("native")).unwrap();
        std::fs::write(root.join("SparManifest.spar"), concat!(
            "var sparConfig: Record = { name: \"probe\"; version: \"0.1.0\"; kind: \"library\";\n",
            "native: { module: \"nativeProbe\"; abi: \"spar-native-1\"; interface: \"native/interface.json\"; }; };\n",
        )).unwrap();
        std::fs::write(
            root.join("native/interface.json"),
            r#"{
            "format_version": 1,
            "module": "nativeProbe",
            "types": ["ProbeHandle"],
            "functions": [{"name":"open","params":[],"ret":"ProbeHandle"}]
        }"#,
        )
        .unwrap();
        let source =
            "use mod nativeProbe;\nfn open() -> ProbeHandle { return nativeProbe.open(); };\n";
        let state = SparLanguageServer::analyze_path(source, &root.join("src/lib.spar"));
        assert!(state.errors.is_empty(), "{:?}", state.errors);
        let symbols = state.symbols.as_ref().expect("native symbols");
        let items = member_completion_items("nativeProbe.", "nativeProbe.".len(), symbols).unwrap();
        assert!(items.iter().any(
            |item| item.label == "open" && item.detail.as_deref() == Some("() -> ProbeHandle")
        ));
        let call = "nativeProbe.open()";
        assert_eq!(
            native_function_hover_at(call, call.find("open").unwrap() + 2, "open", symbols)
                .as_deref(),
            Some("```spar\nnativeProbe.open() -> ProbeHandle\n```")
        );
    }

    #[test]
    fn broken_native_interface_is_reported_by_language_server() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("SparManifest.spar"),
            "var sparConfig: Record = { name: \"probe\"; version: \"0.1.0\"; kind: \"library\"; native: { module: \"nativeProbe\"; abi: \"spar-native-1\"; interface: \"native/missing.json\"; }; };\n").unwrap();
        let state = SparLanguageServer::analyze_path(
            "fn main() -> int { return 0; };",
            &root.join("src/lib.spar"),
        );
        assert!(
            state
                .errors
                .iter()
                .any(|e| e.to_string().contains("native interface")),
            "{:?}",
            state.errors
        );
    }

    #[test]
    fn transitive_package_native_types_resolve_from_static_interface() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("tcp/src")).unwrap();
        std::fs::create_dir_all(root.join("tcp/native")).unwrap();
        std::fs::write(root.join("SparManifest.spar"),
            "var sparConfig: Record = { name: \"app\"; version: \"0.1.0\"; kind: \"application\"; dependencies: { tcp: \"path:tcp\"; }; };\n").unwrap();
        std::fs::write(root.join("tcp/SparManifest.spar"),
            "var sparConfig: Record = { name: \"tcp\"; version: \"0.1.0\"; kind: \"library\"; native: { module: \"nativeProbe\"; abi: \"spar-native-1\"; interface: \"native/interface.json\"; }; };\n").unwrap();
        std::fs::write(
            root.join("tcp/native/interface.json"),
            r#"{
            "format_version":1,"module":"nativeProbe","types":["ProbeHandle"],
            "functions":[{"name":"open","params":[],"ret":"ProbeHandle"}]
        }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("tcp/src/lib.spar"),
            "use mod nativeProbe;\nexport fn open() -> ProbeHandle { return nativeProbe.open(); };\n",
        )
        .unwrap();
        let mut lock = spar::package::Lockfile::default();
        lock.root.insert("tcp".into(), "tcp@0.1.0".into());
        lock.packages.insert(
            "tcp@0.1.0".into(),
            spar::package::LockedPackage {
                name: "tcp".into(),
                version: "0.1.0".into(),
                source: spar::package::LockedSource::Path {
                    path: root.join("tcp").to_string_lossy().into_owned(),
                },
                integrity: None,
                entry: "src/lib.spar".into(),
                dependencies: Default::default(),
            },
        );
        lock.write_atomically(&root.join("SparLock.spar")).unwrap();
        let source = "use pkg tcp::{ open };\nfn main() -> ProbeHandle { return open(); };\n";
        let state = SparLanguageServer::analyze_path(source, &root.join("src/main.spar"));
        assert!(state.errors.is_empty(), "{:?}", state.errors);
    }

    #[test]
    fn native_manifest_completion_uses_camel_case_targets() {
        let source = "var sparConfig: Record = {\n    native: {\n        \n    };\n};\n";
        let items = package_metadata_completion_items(
            std::path::Path::new("SparManifest.spar"),
            source,
            source.find("        \n").unwrap() + 8,
        )
        .unwrap();
        assert!(items.iter().any(|item| item.label == "linuxX8664Gnu"));
        assert!(items.iter().any(|item| item.label == "interface"));
        assert!(!items.iter().any(|item| item.label.contains('_')));
    }

    #[test]
    fn manifest_runtime_errors_are_diagnostics() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("SparManifest.spar");
        let base = "var sparConfig: Record = {\n    name: \"a\";\n    version: \"1.0.0\";\n    kind: \"application\";\n";
        let errors = |runtime: &str| {
            SparLanguageServer::analyze_path(
                &format!("{base}    runtime: {{\n{runtime}    }};\n}};\n"),
                &path,
            )
            .errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
        };
        assert!(errors("        turbo: true;\n").contains("unknown runtime setting 'turbo'"));
        assert!(errors("        jit: \"no\";\n").contains("expects true/false"));
        assert!(errors("        asyncWorkers: 0;\n").contains("positive integer"));
        let ok = errors("        jit: false;\n        asyncWorkers: 4;\n");
        assert!(!ok.contains("Runtime"), "{ok}");
    }

    #[test]
    fn manifest_runtime_completion_hover_and_values() {
        let path = std::path::Path::new("SparManifest.spar");
        let source = "var sparConfig: Record = {\n    runtime: {\n        \n    };\n};\n";
        let fields =
            package_metadata_completion_items(path, source, source.find("        \n").unwrap() + 8)
                .expect("runtime key completion");
        for label in [
            "vm",
            "bytecode",
            "jit",
            "native",
            "nativeDebug",
            "asyncWorkers",
            "nativeModules",
        ] {
            assert!(fields.iter().any(|i| i.label == label), "missing {label}");
        }
        let source = "var sparConfig: Record = {\n    runtime: {\n        jit: ;\n    };\n};\n";
        let offset = source.find("jit: ;").unwrap() + "jit: ".len();
        let values = package_metadata_completion_items(path, source, offset).expect("bool values");
        assert_eq!(
            values.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            ["true", "false"]
        );
        // already-set keys are not offered again
        let source = "var sparConfig: Record = {\n    runtime: {\n        jit: false;\n        \n    };\n};\n";
        let offset = source.rfind("    ").unwrap() + 4;
        let fields = package_metadata_completion_items(path, source, offset).unwrap();
        assert!(!fields.iter().any(|i| i.label == "jit"));
        // hover on the key documents it and names the env var
        let source =
            "var sparConfig: Record = {\n    runtime: {\n        asyncWorkers: 2;\n    };\n};\n";
        let offset = source.find("asyncWorkers").unwrap() + 3;
        let text = runtime_key_hover_at(path, source, offset).expect("hover");
        assert!(
            text.contains("SPAR_ASYNC_WORKERS") && text.contains("--runtime asyncWorkers="),
            "{text}"
        );
        // not on the value
        let offset = source.find("2;").unwrap();
        assert!(runtime_key_hover_at(path, source, offset).is_none());
    }

    #[test]
    fn manifest_completion_offers_fields_and_kind_values() {
        let path = std::path::Path::new("SparManifest.spar");
        let source = "var sparConfig: Record = {\n    \n};\n";
        let fields =
            package_metadata_completion_items(path, source, source.find("    ").unwrap() + 4)
                .expect("package field completion");
        for label in ["name", "version", "kind", "entry"] {
            assert!(
                fields.iter().any(|item| item.label == label),
                "missing {label}"
            );
        }

        let source = "var sparConfig: Record = {\n    kind: \"\";\n};\n";
        let offset = source.find("\"\"").unwrap() + 1;
        let values = package_metadata_completion_items(path, source, offset)
            .expect("package kind completion");
        assert_eq!(
            values
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["application", "library", "config"]
        );
    }

    #[test]
    fn record_manifest_completion_uses_compiler_schema_and_env_options() {
        let path = std::path::Path::new("SparManifest.spar");
        let source = "var sparConfig: Record = {\n    \n};\n";
        let fields =
            package_metadata_completion_items(path, source, source.find("    ").unwrap() + 4)
                .unwrap();
        for field in spar::package::metadata::MANIFEST_FIELDS {
            assert!(
                fields.iter().any(|item| item.label == field.name),
                "{}",
                field.name
            );
        }
        let source = "var sparConfig: Record = {\n    env: { PORT: getEnvOr(\n    };\n};\n";
        let options = package_metadata_completion_items(
            path,
            source,
            source.find("getEnvOr(").unwrap() + "getEnvOr(".len(),
        )
        .unwrap();
        assert!(options.iter().any(|item| item.label == "key"));
        assert!(options.iter().any(|item| item.label == "fallback"));
    }

    #[test]
    fn semantic_tokens_classify_pkg_as_a_keyword() {
        let src = "use pkg std::{ println };\n";
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "pkg", src).unwrap().token_type,
            TT_DECLARATION_KEYWORD
        );
    }

    #[test]
    fn lsp_resolves_extensionless_selective_import_to_real_file() {
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("helper.spar");
        std::fs::write(&helper, "export function answer() -> int { return 42; };\n").unwrap();
        let source = "use mod helper::{ answer };\nfunction main() -> int { return answer(); };\n";
        let main = temp.path().join("main.spar");
        let uri = Url::from_file_path(&main).unwrap();
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        assert_eq!(state.spliced_import_paths.get("helper"), Some(&helper));
        let location =
            definition_at(&uri, &state, word_pos(source, "answer", 1)).expect("definition");
        assert_eq!(location.uri, Url::from_file_path(&helper).unwrap());
    }

    #[test]
    fn lsp_uses_compiler_roots_for_nested_local_modules() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src/controllers")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("SparManifest.spar"),
            "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; };"
        ).unwrap();
        std::fs::write(
            root.join("src/controllers/db.spar"),
            "export function value() -> int { return 1; };",
        )
        .unwrap();
        std::fs::write(
            root.join("shared/config.spar"),
            "export function value() -> int { return 2; };",
        )
        .unwrap();
        let main = root.join("src/main.spar");
        let source = "use mod controllers::db; use mod app::shared::config; function main() -> int { return db::value() + config::value(); };";
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        assert_eq!(
            state.import_paths.get("db"),
            Some(&root.join("src/controllers/db.spar"))
        );
        assert_eq!(
            state.import_paths.get("config"),
            Some(&root.join("shared/config.spar"))
        );
        let local = import_path_completion_items(&root.join("src"), "controllers::d", false);
        assert!(local
            .iter()
            .any(|item| item.label.contains("controllers::db")));
        let app = import_path_completion_items(&root.join("src"), "app::shared::c", false);
        assert!(app
            .iter()
            .any(|item| item.label.contains("app::shared::config")));
    }

    #[test]
    fn lsp_resolves_bundled_std_package_submodule_and_definition() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main.spar");
        let source = concat!(
            "use pkg std::fs::{ readText };\n",
            "function main() -> int { var value: string = readText(path: \"missing\"); return len(value: value); };\n",
        );
        let uri = Url::from_file_path(&main).unwrap();
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        let expected = state
            .spliced_import_paths
            .get("std/fs")
            .cloned()
            .expect("resolved std/fs path");
        assert!(
            expected.ends_with(std::path::Path::new("stdlib/src/fs.spar")),
            "{}",
            expected.display()
        );
        let location =
            definition_at(&uri, &state, word_pos(source, "readText", 1)).expect("std definition");
        assert_eq!(location.uri, Url::from_file_path(&expected).unwrap());
    }

    #[test]
    fn lsp_resolves_third_party_and_transitive_package_imports_from_lock_scope() {
        use std::collections::BTreeMap;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("src");
        let toolkit = root.join("toolkit");
        let toolkit_src = toolkit.join("src");
        let colors = root.join("colors");
        let colors_src = colors.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&toolkit_src).unwrap();
        std::fs::create_dir_all(&colors_src).unwrap();

        std::fs::write(
            root.join(spar::package::PACKAGE_MANIFEST_FILE),
            "var sparConfig: Record = { name: \"app\"; version: \"0.1.0\"; kind: \"application\"; entry: \"src/main.spar\"; dependencies: { toolkit: \"path:./toolkit\"; }; };\n",
        )
        .unwrap();
        std::fs::write(
            toolkit_src.join("lib.spar"),
            concat!(
                "use pkg colors::{ red };\n",
                "export function color() -> string { return red(); };\n",
            ),
        )
        .unwrap();
        std::fs::write(
            colors_src.join("lib.spar"),
            "export function red() -> string { return \"#f00\"; };\n",
        )
        .unwrap();

        let toolkit_id = "path-toolkit".to_string();
        let colors_id = "path-colors".to_string();
        let mut lock = spar::package::Lockfile::default();
        lock.root.insert("toolkit".into(), toolkit_id.clone());
        lock.packages.insert(
            toolkit_id.clone(),
            spar::package::LockedPackage {
                name: "toolkit".into(),
                version: "1.0.0".into(),
                source: spar::package::LockedSource::Path {
                    path: toolkit.to_string_lossy().into_owned(),
                },
                integrity: None,
                entry: "src/lib.spar".into(),
                dependencies: BTreeMap::from([("colors".into(), colors_id.clone())]),
            },
        );
        lock.packages.insert(
            colors_id,
            spar::package::LockedPackage {
                name: "colors".into(),
                version: "1.0.0".into(),
                source: spar::package::LockedSource::Path {
                    path: colors.to_string_lossy().into_owned(),
                },
                integrity: None,
                entry: "src/lib.spar".into(),
                dependencies: BTreeMap::new(),
            },
        );
        lock.write_atomically(&root.join(spar::package::PACKAGE_LOCK_FILE))
            .unwrap();

        let main = src.join("main.spar");
        let source = concat!(
            "use pkg toolkit::{ color };\n",
            "function main() -> int { var value: string = color(); return len(value: value); };\n",
        );
        let uri = Url::from_file_path(&main).unwrap();
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        assert_eq!(
            state.spliced_import_paths.get("toolkit"),
            Some(&toolkit_src.join("lib.spar"))
        );
        let location =
            definition_at(&uri, &state, word_pos(source, "color", 1)).expect("package definition");
        assert_eq!(
            location.uri,
            Url::from_file_path(toolkit_src.join("lib.spar")).unwrap()
        );
    }

    #[test]
    fn lsp_prelude_native_capabilities_do_not_surface_as_user_diagnostics() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main.spar");
        let source = concat!(
            "struct App { name: string = \"demo\"; };\n",
            "function main() -> int { var app: App = App(); println(value: app.name); return len(value: app.name); };\n",
        );
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(
            state.diagnostics().is_empty(),
            "prelude native capabilities must resolve inside LSP analysis: {:?}",
            state.diagnostics()
        );
    }

    #[test]
    fn lsp_namespace_std_import_populates_import_symbols_for_hover_and_completion() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main.spar");
        let source = "use pkg std::fs as fs;\nfunction main() -> int { var text: string = fs::readText(path: \"x\"); return len(value: text); };\n";
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.diagnostics().is_empty(), "{:?}", state.diagnostics());
        let symbols = state
            .effective_import_symbols()
            .get("fs")
            .expect("std/fs symbols");
        assert!(symbols.functions.contains_key("readText"));
        let items = import_completion_items(symbols);
        assert!(items.iter().any(|item| item.label == "readText"));
        let hover = format_import_hover("fs", symbols);
        assert!(hover.contains("readText"), "{hover}");
    }

    #[test]
    fn decoder_completion_offers_native_and_scoc_names() {
        let source = "__shell { df | from ";
        let items = decoder_completion_items(source, source.len()).expect("decoder completion");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"csv"), "{labels:?}");
        assert!(labels.contains(&"df"), "{labels:?}");
        assert!(labels.contains(&"env"), "{labels:?}");
        assert!(
            !labels.contains(&"ping-s"),
            "compatibility aliases stay explicit: {labels:?}"
        );
    }

    #[test]
    fn decoder_completion_scoc_namespace_includes_streaming_aliases() {
        let source = "__shell { ping 1.1.1.1 | from scoc::";
        let items = decoder_completion_items(source, source.len()).expect("SCOC completion");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"ping"), "{labels:?}");
        assert!(labels.contains(&"ping-s"), "{labels:?}");
        // `csv`/`toml`/`yaml` are no longer safe guards here: SCOC's JC-parity
        // catalog now registers its own parsers under those names too, distinct
        // from the native codecs. `jsonl` has no SCOC counterpart, so it still
        // proves codec-kind entries don't leak into the `scoc::` list.
        assert!(
            !labels.contains(&"jsonl"),
            "native codecs do not belong in scoc::: {labels:?}"
        );
    }

    #[test]
    fn decoder_completion_codec_namespace_includes_native_aliases() {
        let source = "__shell { cat x | from codec::";
        let items = decoder_completion_items(source, source.len()).expect("codec completion");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"yaml"), "{labels:?}");
        assert!(labels.contains(&"yml"), "{labels:?}");
        assert!(labels.contains(&"jsonl"), "{labels:?}");
        assert!(labels.contains(&"ndjson"), "{labels:?}");
        assert!(
            !labels.contains(&"df"),
            "SCOC parsers do not belong in codec::: {labels:?}"
        );
    }

    #[test]
    fn decoder_completion_custom_namespace_is_recognized_but_empty() {
        let source = "__shell { cat x | from custom::";
        let items =
            decoder_completion_items(source, source.len()).expect("custom completion context");
        assert!(
            items.is_empty(),
            "custom parser declarations are not implemented yet: {items:?}"
        );
    }

    #[test]
    fn decoder_option_completion_is_capability_aware() {
        let source = "__shell { df | from df(";
        let items = decoder_completion_items(source, source.len()).expect("df options");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"raw"), "{labels:?}");
        assert!(labels.contains(&"streaming"), "{labels:?}");
        assert!(!labels.contains(&"ignoreErrors"), "{labels:?}");

        let source = "__shell { ping 1.1.1.1 | from ping(";
        let items = decoder_completion_items(source, source.len()).expect("ping options");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"raw"), "{labels:?}");
        assert!(labels.contains(&"ignoreErrors"), "{labels:?}");
        assert!(labels.contains(&"streaming"), "{labels:?}");
    }

    #[test]
    fn decoder_option_completion_does_not_repeat_used_options() {
        let source = "__shell { ping 1.1.1.1 | from ping(raw: true, ";
        let items = decoder_completion_items(source, source.len()).expect("remaining ping options");
        let labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert!(!labels.contains(&"raw"), "{labels:?}");
        assert!(labels.contains(&"ignoreErrors"), "{labels:?}");
        assert!(labels.contains(&"streaming"), "{labels:?}");
    }

    #[test]
    fn decoder_hover_describes_scoc_parser_and_alias() {
        let source = "__shell { df | from df }";
        let offset = source.rfind("df").unwrap();
        let hover = decoder_hover_at(source, offset).expect("df decoder hover");
        assert!(hover.contains("SCOC command-output parser"), "{hover}");
        assert!(hover.contains("Output: Table"), "{hover}");
        assert!(hover.contains("Platforms: Linux, macOS"), "{hover}");
        assert!(hover.contains("JC baseline: 1.26.0"), "{hover}");
        assert!(hover.contains("Raw mode: yes"), "{hover}");
        assert!(hover.contains("Streaming: no"), "{hover}");

        let source = "__shell { ping 1.1.1.1 | from scoc::ping-s }";
        let offset = source.rfind("ping-s").unwrap();
        let hover = decoder_hover_at(source, offset).expect("ping-s alias hover");
        assert!(hover.contains("compatibility alias for `ping`"), "{hover}");
    }

    #[test]
    fn lsp_compiler_diagnostics_cover_decoder_failures() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main.spar");

        let cases = [
            (
                "function main() -> __shell { return __shell { printf x | from does-not-exist; }; };",
                "unknown SCOC parser `does-not-exist`",
            ),
            (
                "function main() -> __shell { return __shell { printf x | from df(nope: true); }; };",
                "unknown option `nope`",
            ),
            (
                "function main() -> __shell { return __shell { printf x | from df(raw: \"yes\"); }; };",
                "decoder option `raw` expects bool",
            ),
            (
                "function main() -> __shell { return __shell { printf x | from df(streaming: true); }; };",
                "does not support streaming",
            ),
        ];

        for (source, expected) in cases {
            let state = SparLanguageServer::analyze_path(source, &main);
            let rendered = state
                .diagnostics()
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                rendered.contains(expected),
                "expected {expected:?}, got: {rendered}"
            );
        }
    }

    #[test]
    fn semantic_tokens_classify_decoder_namespace_name_and_option() {
        let src = "function main() -> __shell { return __shell { printf x | from scoc::ping(raw: true); }; };\n";
        let tokens = decode_semantic_tokens(src);
        assert_eq!(
            find_tok(&tokens, "from", src).unwrap().token_type,
            TT_KEYWORD
        );
        assert_eq!(
            find_tok(&tokens, "scoc", src).unwrap().token_type,
            TT_NAMESPACE
        );
        assert_eq!(
            find_tok(&tokens, "ping", src).unwrap().token_type,
            TT_SHELL_ARGUMENT
        );
        assert_eq!(
            find_tok(&tokens, "raw", src).unwrap().token_type,
            TT_PROPERTY
        );
    }
}

impl SparLanguageServer {
    pub(crate) async fn hover_raw(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let docs = self.documents.lock().await;
        let state = match docs.get(&uri) {
            Some(s) => s,
            None => return Ok(None),
        };
        let decoder_offset = lsp_pos_to_byte_offset(&state.source, pos);
        if matches!(
            lexical_state_at(&state.source, decoder_offset),
            CursorLexicalState::LineComment | CursorLexicalState::BlockComment
        ) {
            return Ok(None);
        }
        if let Some(value) = attribute_intelligence::attribute_hover_at_with_registry(
            &state.source,
            decoder_offset,
            state.ast.as_ref(),
            state.attributes.as_ref(),
        ) {
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }
        if let Some(value) = uri
            .to_file_path()
            .ok()
            .and_then(|path| runtime_key_hover_at(&path, &state.source, decoder_offset))
        {
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }
        if let Some(value) = decoder_hover_at(&state.source, decoder_offset) {
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }

        let symbols = match state.symbols.as_ref().or(state.repaired_symbols.as_ref()) {
            Some(s) => s,
            None => return Ok(None),
        };

        if let Some(value) = pipeline_operator_hover_at(state, symbols, decoder_offset) {
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }

        let word = word_at_position(&state.source, pos);
        if word == "Self" {
            if let Some(trait_decl) = self_trait_at_offset(state, decoder_offset) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: format!(
                            "`Self` is the concrete type implementing trait `{}`.",
                            trait_decl.name
                        ),
                    }),
                    range: None,
                }));
            }
            if let Some(owner) = self_owner_at_offset(state, decoder_offset) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: format!("```spar\nSelf = {}\n```", format_spar_type(owner)),
                    }),
                    range: None,
                }));
            }
        }
        if let Some(value) = native_function_hover_at(
            &state.source,
            lsp_pos_to_byte_offset(&state.source, pos),
            &word,
            symbols,
        ) {
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }

        if !word.is_empty() {
            if let Some(program) = &state.ast {
                let offset = lsp_pos_to_byte_offset(&state.source, pos);
                if let Some(value) = task_hover_at_offset(program, &state.source, offset, &word) {
                    return Ok(Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        }),
                        range: None,
                    }));
                }
            }

            let index = self.workspace_index.lock().await;
            if let Some(value) = indexed_method_hover_at(&uri, state, pos, &index) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
            drop(index);

            if let Some(value) = local_binding_hover_at(state, pos) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }

            {
                let spans = effective_ast(state)
                    .map(|ast| typed_map_of(&ast, symbols, state.source.len()))
                    .unwrap_or_default();
                let byte = lsp_pos_to_byte_offset(&state.source, pos);
                let typed = member_hover(state, symbols, &spans, byte)
                    .or_else(|| private_local_field_hover(state, symbols, &spans, byte, &uri))
                    .or_else(|| named_argument_hover(state, symbols, &spans, byte));
                if let Some(value) = typed {
                    return Ok(Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        }),
                        range: None,
                    }));
                }
            }

            // An unresolved member must not borrow an unrelated global or struct field's hover.
            if let Some((start, _)) = word_bounds(&state.source, decoder_offset) {
                let bytes = state.source.as_bytes();
                if start > 0 && bytes[start - 1] == b'.' && (start < 2 || bytes[start - 2] != b'.')
                {
                    return Ok(None);
                }
            }
        }

        // Case 0: import alias hover
        if !word.is_empty() {
            let imp_sym = &state.import_symbols;
            if let Some(imported_sym) = imp_sym.get(word.as_str()) {
                let mut value = format_import_hover(&word, imported_sym);
                value.push_str(&imported_module_doc_suffix(
                    &*self.workspace_index.lock().await,
                    state,
                    &word,
                ));
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 0b: word is a struct/field inside an import path (e.g. hover on `Minor` in `base::Minor::port`)
        if !word.is_empty() {
            if let Some(prefix) = path_prefix_before_word(&state.source, pos) {
                let imp_syms = &state.import_symbols;
                if let Some(imported_sym) = imp_syms.get(&prefix[0]) {
                    if !imported_symbol_visible(imported_sym, &prefix[1..], &word) {
                        return Ok(None);
                    }
                    if prefix.len() == 1 {
                        // hovering on struct name: base::[Minor]
                        let sec_path = vec![word.clone()];
                        if let Some(struct_entry) = imported_sym.structs.get(&sec_path) {
                            let mut public_entry = struct_entry.clone();
                            public_entry.fields.retain(|_, field| !field.is_private);
                            let mut value =
                                format_hover_struct(imported_sym, &sec_path, &public_entry, None);
                            value.push_str(&imported_doc_suffix(
                                &*self.workspace_index.lock().await,
                                state,
                                &prefix[0],
                                &word,
                            ));
                            return Ok(Some(Hover {
                                contents: HoverContents::Markup(MarkupContent {
                                    kind: MarkupKind::Markdown,
                                    value,
                                }),
                                range: None,
                            }));
                        }
                        // hovering on exported var name: base::[namespace]
                        if let Some(spar::resolver::GlobalEntry::Var {
                            ty, exported: true, ..
                        }) = imported_sym.globals.get(&word)
                        {
                            let mut value = format!(
                                "```spar\nexport var {}: {}\n```",
                                word,
                                format_spar_type(ty)
                            );
                            value.push_str(&imported_doc_suffix(
                                &*self.workspace_index.lock().await,
                                state,
                                &prefix[0],
                                &word,
                            ));
                            return Ok(Some(Hover {
                                contents: HoverContents::Markup(MarkupContent {
                                    kind: MarkupKind::Markdown,
                                    value,
                                }),
                                range: None,
                            }));
                        }
                        // hovering on function name: base::[main]
                        if let Some(entry) = imported_sym.functions.get(&word) {
                            if !entry.is_private {
                                let offset = lsp_pos_to_byte_offset(&state.source, pos);
                                let selected = selected_overload_span(state, offset);
                                let entries = std::iter::once(entry)
                                    .chain(imported_sym.overloads.get(&word).into_iter().flatten())
                                    .filter(|entry| {
                                        selected.as_ref().is_none_or(|span| {
                                            entry.span.start == span.start
                                                && entry.span.end == span.end
                                        })
                                    });
                                let mut value = entries
                                    .map(|entry| format_hover_function(&word, entry, None))
                                    .collect::<Vec<_>>()
                                    .join("\n\n");
                                value.push_str(&imported_doc_suffix(
                                    &*self.workspace_index.lock().await,
                                    state,
                                    &prefix[0],
                                    &word,
                                ));
                                return Ok(Some(Hover {
                                    contents: HoverContents::Markup(MarkupContent {
                                        kind: MarkupKind::Markdown,
                                        value,
                                    }),
                                    range: None,
                                }));
                            }
                        }
                    } else {
                        // hovering on field: base::StructName::[fieldName]
                        let sec_path = prefix[1..].to_vec();
                        if let Some(struct_entry) = imported_sym.structs.get(&sec_path) {
                            if let Some(field) = struct_entry.fields.get(&word) {
                                let ty_str =
                                    field.ty.as_ref().map(format_spar_type).unwrap_or_else(|| {
                                        resolve_field_type_display(imported_sym, &sec_path, &word)
                                    });
                                let mut value = format!("```spar\n{}: {}\n```", word, ty_str);
                                value.push_str(&imported_doc_suffix(
                                    &*self.workspace_index.lock().await,
                                    state,
                                    &prefix[0],
                                    &format!("{}::{word}", sec_path.join("::")),
                                ));
                                return Ok(Some(Hover {
                                    contents: HoverContents::Markup(MarkupContent {
                                        kind: MarkupKind::Markdown,
                                        value,
                                    }),
                                    range: None,
                                }));
                            }
                        }
                    }
                }
            }
        }

        // Case 0c: word is a field in a same-file path like Server::rateLimit::[enabled]
        if !word.is_empty() {
            if let Some(prefix) = path_prefix_before_word(&state.source, pos) {
                let imp_syms = &state.import_symbols;
                if !imp_syms.contains_key(&prefix[0]) {
                    let prefix_owned: Vec<String> = prefix.to_vec();
                    if let Some(struct_entry) = symbols.structs.get(&prefix_owned) {
                        if let Some(field) = struct_entry.fields.get(&word) {
                            let ty_str =
                                field.ty.as_ref().map(format_spar_type).unwrap_or_else(|| {
                                    resolve_field_type_display(symbols, &prefix_owned, &word)
                                });
                            let value = format!(
                                "```spar\n(field) {}: {} in `[{}]`\n```",
                                word,
                                ty_str,
                                prefix_owned.join(".")
                            );
                            return Ok(Some(Hover {
                                contents: HoverContents::Markup(MarkupContent {
                                    kind: MarkupKind::Markdown,
                                    value,
                                }),
                                range: None,
                            }));
                        }
                    }
                }
            }
        }

        // Case 1: global variable hover
        if !word.is_empty() {
            if let Some(entry) = symbols.globals.get(&word) {
                let mut value = format_hover_global(&word, entry, symbols.constants.get(&word));
                value.push_str(&indexed_doc_suffix(
                    &*self.workspace_index.lock().await,
                    &uri,
                    &word,
                ));
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 2: top-level struct name (path == [word])
        if !word.is_empty() {
            let top_key = vec![word.clone()];
            if let Some(struct_entry) = symbols.structs.get(&top_key) {
                let value =
                    format_hover_struct(symbols, &top_key, struct_entry, Some(&state.source));
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 3: nested struct — word matches a non-first segment of any path
        if !word.is_empty() {
            for (path, struct_entry) in &symbols.structs {
                if path.len() > 1
                    && path.last().map(|s| s.as_str()) == Some(word.as_str())
                    && !is_internal_dependency_name(&path[0])
                {
                    let value =
                        format_hover_struct(symbols, path, struct_entry, Some(&state.source));
                    return Ok(Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        }),
                        range: None,
                    }));
                }
            }
        }

        // Case 4: struct field — word matches a field name in the struct the
        // cursor is textually inside. Deliberately does NOT fall back to an
        // ambiguous scan across every struct sharing that field name here —
        // more precise mechanisms (function/type/enum names, then type-checker
        // expression inference) get a chance first; seeing the wrong struct's
        // field type is worse than briefly falling through. The ambiguous
        // fallback still runs, as an actual last resort, right before `Ok(None)`.
        if !word.is_empty() {
            let offset = lsp_pos_to_byte_offset(&state.source, pos);
            // Find the innermost struct whose span contains the cursor.
            let containing_path: Option<Vec<String>> = state.ast.as_ref().and_then(|prog| {
                use spar::ast::TopLevelItem;
                prog.items
                    .iter()
                    .filter_map(|item| {
                        if let TopLevelItem::Struct(sd) = item {
                            if sd.span.start <= offset && offset <= sd.span.end {
                                Some(vec![sd.name.clone()])
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                    .next_back() // innermost (last) enclosing struct
            });

            let field_hover = containing_path.as_ref().and_then(|path| {
                symbols
                    .structs
                    .get(path)
                    .and_then(|sec| sec.fields.get(&word).map(|field| (path.clone(), field)))
            });

            if let Some((path, field)) = field_hover {
                let ty_str = field
                    .ty
                    .as_ref()
                    .map(format_spar_type)
                    .unwrap_or_else(|| resolve_field_type_display(symbols, &path, &word));
                let value = format!(
                    "```spar\n(field) {}: {} in `[{}]`\n```",
                    word,
                    ty_str,
                    path.join(".")
                );
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 5: user-defined function
        if !word.is_empty() {
            if let Some(entry) = symbols.functions.get(&word) {
                let offset = lsp_pos_to_byte_offset(&state.source, pos);
                let selected = selected_overload_span(state, offset);
                let entries = std::iter::once(entry)
                    .chain(symbols.overloads.get(&word).into_iter().flatten())
                    .filter(|entry| {
                        selected.as_ref().is_none_or(|span| {
                            entry.span.start == span.start && entry.span.end == span.end
                        })
                    });
                let value = entries
                    .map(|entry| format_hover_function(&word, entry, Some(&state.source)))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 5b/5c/5d: `struct Name { ... }`, `enum Name { ... }` (bare or
        // `Name::Variant`), and `functionGroup Name { ... }` (bare or
        // `Name::member`) declarations/references.
        if !word.is_empty() {
            if let Some(value) = hover_type_enum_group(symbols, &state.source, pos, &word) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 6: `if` keyword — report branch presence from AST
        if word == "if" {
            if let Some(ast) = &state.ast {
                let offset = lsp_pos_to_byte_offset(&state.source, pos);
                let has_else = find_if_at_offset(ast, offset).unwrap_or(false);
                let desc = if has_else {
                    "then + else branches"
                } else {
                    "then only (no else)"
                };
                let value = format!("```spar\nif/else — {}\n```", desc);
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 7: `for` keyword — list comprehension
        if word == "for" {
            let value = "```spar\nfor x in list { expr } — list comprehension\n```".to_string();
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: None,
            }));
        }

        // Case 8: computed expression results; names use symbol hovers below.
        if let Some(ast) = &state.ast {
            let offset = lsp_pos_to_byte_offset(&state.source, pos);
            if let Some(value) = expression_result_hover_at(ast, &state.source, symbols, offset) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        // Case 9: index expression — find `[...]` at cursor and return element type
        if let Some(ast) = &state.ast {
            let offset = lsp_pos_to_byte_offset(&state.source, pos);
            if let Some(elem_ty) = find_index_elem_type_at_offset(ast, symbols, offset) {
                let value = format!("```spar\n: {}\n```", format_spar_type(&elem_ty));
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }

        {
            let spans = effective_ast(state)
                .map(|ast| typed_map_of(&ast, symbols, state.source.len()))
                .unwrap_or_default();
            let byte = lsp_pos_to_byte_offset(&state.source, pos);
            if let Some(value) = typed_identifier_hover(state, &spans, byte) {
                return Ok(Some(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    }),
                    range: None,
                }));
            }
        }
        Ok(None)
    }

    pub(crate) async fn completion_raw(
        &self,
        params: CompletionParams,
    ) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

        let docs = self.documents.lock().await;
        let state = match docs.get(&uri) {
            Some(s) => s,
            None => return Ok(Some(CompletionResponse::Array(keyword_items()))),
        };

        if is_cursor_in_block_comment(&state.source, pos) {
            return Ok(None);
        }

        let offset = lsp_pos_to_byte_offset(&state.source, pos);
        let recovered_attribute_program = if state.ast.is_none() {
            let options = uri.to_file_path().ok().map_or_else(
                || Self::compile_options(std::path::Path::new(".")),
                |path| Self::compile_options_for_path(&path),
            );
            attribute_intelligence::program_without_incomplete_attribute(
                &state.source,
                offset,
                options,
            )
        } else {
            None
        };
        if let Some(items) = attribute_intelligence::attribute_completion_items_with_registry(
            &state.source,
            offset,
            state.ast.as_ref().or_else(|| {
                recovered_attribute_program
                    .as_ref()
                    .map(|(program, _)| program)
            }),
            state.attributes.as_ref().or_else(|| {
                recovered_attribute_program
                    .as_ref()
                    .map(|(_, registry)| registry)
            }),
        ) {
            return Ok(Some(CompletionResponse::Array(items)));
        }
        if let Some(items) = decoder_completion_items(&state.source, offset) {
            return Ok(Some(CompletionResponse::Array(items)));
        }
        if let Ok(path) = uri.to_file_path() {
            if let Some(items) = package_metadata_completion_items(&path, &state.source, offset) {
                return Ok(Some(CompletionResponse::Array(items)));
            }
        }

        let repaired_ast = effective_ast(state);
        let context = editor_context(&state.source, repaired_ast.as_deref(), offset);

        // `|` is a typed expression boundary, so stage completion is narrower
        // than ordinary expression completion: only callables whose first
        // parameter accepts the piped value are offered. This path is text
        // tolerant and therefore works while the stage itself is incomplete.
        if !matches!(
            context,
            EditorContext::Suppressed
                | EditorContext::ImportPath { .. }
                | EditorContext::SelectiveImport { .. }
        ) {
            if let Some(symbols) = state.effective_symbols() {
                let snippets = self.client_features.lock().await.completion_snippets;
                let type_map = repaired_ast
                    .as_deref()
                    .map(|ast| typed_map_of(ast, symbols, state.source.len()));
                if let Some(items) = structured_pipe_completion_items(
                    &state.source,
                    offset,
                    symbols,
                    snippets,
                    type_map.as_ref(),
                ) {
                    return Ok(Some(CompletionResponse::Array(items)));
                }
            }
        }

        let structured_pipe_trigger = params.context.as_ref().is_some_and(|ctx| {
            ctx.trigger_kind == CompletionTriggerKind::TRIGGER_CHARACTER
                && matches!(ctx.trigger_character.as_deref(), Some("|" | ">"))
        });
        if structured_pipe_trigger {
            // A closure delimiter, logical OR, or comparison must not open
            // the full expression list.
            return Ok(None);
        }

        // Punctuation triggers ("(", ",", quote, "/") only help inside calls and
        // imports; elsewhere they would pop a full list after every comma.
        let punctuation_trigger = params.context.as_ref().is_some_and(|ctx| {
            ctx.trigger_kind == CompletionTriggerKind::TRIGGER_CHARACTER
                && matches!(
                    ctx.trigger_character.as_deref(),
                    Some("(" | "," | "\"" | "/")
                )
        });
        if punctuation_trigger && matches!(context, EditorContext::Expression) {
            return Ok(None);
        }
        // `receiver.` (also `receiver.par|`) is a member access wherever it appears,
        // including inside call arguments: offer the receiver type's members only.
        if !matches!(
            context,
            EditorContext::Suppressed
                | EditorContext::ImportPath { .. }
                | EditorContext::SelectiveImport { .. }
        ) {
            if let Some(symbols) = state.effective_symbols() {
                let index = self.workspace_index.lock().await;
                if let Some(items) =
                    typed_member_items_with_types(state, offset, symbols, &index, &uri)
                {
                    return Ok(Some(CompletionResponse::Array(items)));
                }
            }
        }
        match &context {
            EditorContext::Suppressed => return Ok(None),
            EditorContext::ImportPath { prefix, package } => {
                let base = base_dir_from_uri(&uri);
                let mut items = import_path_completion_items(&base, prefix, *package);
                let start =
                    byte_offset_to_lsp_position(&state.source, offset.saturating_sub(prefix.len()));
                let end = byte_offset_to_lsp_position(&state.source, offset);
                for item in &mut items {
                    item.text_edit = Some(CompletionTextEdit::Edit(TextEdit {
                        range: Range { start, end },
                        new_text: item
                            .insert_text
                            .clone()
                            .unwrap_or_else(|| item.label.clone()),
                    }));
                }
                return Ok(Some(CompletionResponse::Array(items)));
            }
            EditorContext::SelectiveImport {
                type_only,
                package,
                path,
                already,
                close_at: _,
            } => {
                let base = base_dir_from_uri(&uri);
                if let Some(path) = path {
                    if let Some(items) = selective_import_completion_items(
                        &base, path, *package, *type_only, already,
                    ) {
                        return Ok(Some(CompletionResponse::Array(items)));
                    }
                }
            }
            EditorContext::CallArguments { .. } => {
                let index = self.workspace_index.lock().await;
                if let Some(items) =
                    named_argument_completion_items(state, &index, &uri, &state.source, offset)
                {
                    return Ok(Some(CompletionResponse::Array(items)));
                }
            }
            _ => {}
        }

        // Task positions are classified from the text alone, so they work even
        // when the file doesn't parse or resolve (no symbols yet).
        if let Some(items) = task_completion_items(&state.source, state.effective_symbols(), offset)
        {
            return Ok(Some(CompletionResponse::Array(items)));
        }

        let symbols = match state.effective_symbols() {
            Some(s) => s,
            None => return Ok(Some(CompletionResponse::Array(keyword_items()))),
        };

        if let Some(items) = member_completion_items(&state.source, offset, symbols) {
            return Ok(Some(CompletionResponse::Array(items)));
        }

        // Case 1: after `path::` — enumerate struct fields, enum variants,
        // function-group members, or imported symbols
        if let Some((path, prefix)) = path_and_prefix_before_cursor(&state.source, pos) {
            if path.as_slice() == ["Self"] {
                let Some(owner) = self_owner_at_offset(state, offset).and_then(owner_name_for_type)
                else {
                    return Ok(Some(CompletionResponse::Array(vec![])));
                };
                let index = self.workspace_index.lock().await;
                let items = indexed_method_items(&index, Some(state), &uri, owner, true)
                    .into_iter()
                    .map(completion_item_from_intel)
                    .filter(|item: &CompletionItem| item.label.starts_with(&prefix))
                    .collect();
                return Ok(Some(CompletionResponse::Array(items)));
            }
            if let Some(struct_entry) = symbols.structs.get(&path) {
                return Ok(Some(CompletionResponse::Array(
                    struct_field_completions(symbols, &path, struct_entry, true)
                        .into_iter()
                        .filter(|item| item.label.starts_with(&prefix))
                        .collect(),
                )));
            }

            if path.len() == 1 {
                if let Some(items) = enum_or_group_path_completions(symbols, &path[0]) {
                    return Ok(Some(CompletionResponse::Array(
                        items
                            .into_iter()
                            .filter(|item| item.label.starts_with(&prefix))
                            .collect(),
                    )));
                }
            }

            if symbols.imports.contains_key(&path[0]) {
                if let Some(imported_sym) = state.effective_import_symbols().get(&path[0]) {
                    if path.len() == 1 {
                        // base:: → top-level exported symbols of imported file
                        let mut items = import_completion_items(imported_sym);
                        let snippets = self.client_features.lock().await.completion_snippets;
                        let index = self.workspace_index.lock().await;
                        for item in &mut items {
                            if item.kind != Some(CompletionItemKind::MODULE) {
                                continue;
                            }
                            let owner = format!("{}::{}", path[0], item.label);
                            if let Some(signature) =
                                constructor_signature_for_visible_owner(state, &index, &uri, &owner)
                            {
                                *item =
                                    constructor_completion_item(&item.label, &signature, snippets);
                            }
                        }
                        if let Some(imported_uri) = state
                            .import_paths
                            .get(&path[0])
                            .and_then(|path| Url::from_file_path(path).ok())
                        {
                            add_indexed_docs(&mut items, &index, &imported_uri);
                        }
                        return Ok(Some(CompletionResponse::Array(
                            items
                                .into_iter()
                                .filter(|item| item.label.starts_with(&prefix))
                                .collect(),
                        )));
                    } else {
                        // base::StructName:: → fields of that struct in imported file
                        let struct_path = path[1..].to_vec();
                        if let Some(struct_entry) = imported_sym.structs.get(&struct_path) {
                            if !imported_sym
                                .structs
                                .get(&vec![struct_path[0].clone()])
                                .is_some_and(|root| root.exported && !root.private)
                            {
                                return Ok(Some(CompletionResponse::Array(vec![])));
                            }
                            return Ok(Some(CompletionResponse::Array(
                                struct_field_completions(
                                    imported_sym,
                                    &struct_path,
                                    struct_entry,
                                    false,
                                )
                                .into_iter()
                                .filter(|item| item.label.starts_with(&prefix))
                                .collect(),
                            )));
                        }
                    }
                }
                return Ok(Some(CompletionResponse::Array(vec![])));
            }

            return Ok(Some(CompletionResponse::Array(vec![])));
        }

        if let Some(expected) = expected_value_type(
            state,
            &*self.workspace_index.lock().await,
            &uri,
            &state.source,
            offset,
        ) {
            if let Some(items) = expected_argument_value_items(
                &expected,
                symbols,
                &local_names_at(&state.source, offset),
                self.client_features.lock().await.completion_snippets,
            ) {
                return Ok(Some(CompletionResponse::Array(items)));
            }
        }

        // Case 2: after bare `:` — type annotation position → offer types
        // `f(a: |)` has a colon too, but it is a named argument, not a type annotation.
        let in_call_value = matches!(
            &context,
            EditorContext::CallArguments {
                value_of: Some(_),
                ..
            }
        );
        if !in_call_value && is_in_type_position(&state.source, pos) {
            let mut items = type_completion_items(symbols);
            add_indexed_docs(&mut items, &*self.workspace_index.lock().await, &uri);
            return Ok(Some(CompletionResponse::Array(items)));
        }

        // Case 3: default expression position — tiered so locals rank first.
        let snippets = self.client_features.lock().await.completion_snippets;
        let mut items: Vec<CompletionItem> =
            scope_completion_items(&local_names_at(&state.source, offset));
        {
            let index = self.workspace_index.lock().await;
            items.extend(constructor_completion_items(
                symbols, &index, &uri, state, snippets,
            ));
        }
        items.extend(run_interpolation_params(&state.source, offset));
        items.extend(
            function_completion_items(&symbols.functions, snippets)
                .into_iter()
                .map(|item| {
                    let tier = if BUILTIN_FUNCTION_NAMES.contains(&item.label.as_str()) {
                        3
                    } else {
                        1
                    };
                    with_tier(item, tier)
                }),
        );
        for (name, entry) in &symbols.globals {
            if is_internal_dependency_name(name) {
                continue;
            }
            let detail = match entry {
                spar::resolver::GlobalEntry::Var { ty, .. } => Some(format_spar_type(ty)),
                spar::resolver::GlobalEntry::Dynamic { .. } => Some("dynamic".to_string()),
            };
            items.push(with_tier(
                CompletionItem {
                    label: name.clone(),
                    kind: Some(CompletionItemKind::VARIABLE),
                    detail,
                    ..Default::default()
                },
                1,
            ));
        }
        {
            let index = self.workspace_index.lock().await;
            for alias in symbols.imports.keys() {
                let documentation = state
                    .import_paths
                    .get(alias)
                    .and_then(|path| Url::from_file_path(path).ok())
                    .and_then(|uri| index.module_doc_for_uri(&uri).map(str::to_string))
                    .map(Documentation::String);
                items.push(with_tier(
                    CompletionItem {
                        label: alias.clone(),
                        kind: Some(CompletionItemKind::MODULE),
                        documentation,
                        ..Default::default()
                    },
                    2,
                ));
            }
        }
        items.extend(builtin_items().into_iter().map(|item| with_tier(item, 3)));
        items.extend(
            type_completion_items(symbols)
                .into_iter()
                .map(|item| with_tier(item, 4)),
        );
        items.extend(keyword_items().into_iter().map(|item| with_tier(item, 9)));

        // In `f(param: |)`, locals whose type matches the parameter come first.
        {
            let index = self.workspace_index.lock().await;
            if let Some(expected) = expected_value_type(state, &index, &uri, &state.source, offset)
            {
                for item in &mut items {
                    let is_local = item
                        .sort_text
                        .as_deref()
                        .is_some_and(|text| text.starts_with("0_"));
                    if is_local && item.detail.as_deref() == Some(expected.as_str()) {
                        item.sort_text = Some(format!("00_{}", item.label));
                    }
                }
            }
        }

        // A local may shadow a same-named global/function: keep the best-ranked
        // (lowest tier) entry per label.
        items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
        let mut seen = HashSet::new();
        items.retain(|item| seen.insert(item.label.clone()));

        add_indexed_docs(&mut items, &*self.workspace_index.lock().await, &uri);

        Ok(Some(CompletionResponse::Array(items)))
    }

    pub(crate) async fn completion_resolve_raw(
        &self,
        item: CompletionItem,
    ) -> Result<CompletionItem> {
        let features = self.client_features.lock().await.clone();
        let index = self.workspace_index.lock().await;
        Ok(enrich_completion_from_index(
            item,
            &index,
            features.completion_resolve_detail,
            features.completion_resolve_documentation,
        ))
    }

    pub(crate) async fn signature_help_raw(
        &self,
        params: SignatureHelpParams,
    ) -> Result<Option<SignatureHelp>> {
        let uri = params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let docs = self.documents.lock().await;
        let Some(state) = docs.get(&uri) else {
            return Ok(None);
        };
        let offset = lsp_pos_to_byte_offset(&state.source, pos);
        let recovered_attribute_program = if state.ast.is_none() {
            let options = uri.to_file_path().ok().map_or_else(
                || Self::compile_options(std::path::Path::new(".")),
                |path| Self::compile_options_for_path(&path),
            );
            attribute_intelligence::program_without_incomplete_attribute(
                &state.source,
                offset,
                options,
            )
        } else {
            None
        };
        if let Some(help) = attribute_intelligence::attribute_signature_help_with_registry(
            &state.source,
            offset,
            state.ast.as_ref().or_else(|| {
                recovered_attribute_program
                    .as_ref()
                    .map(|(program, _)| program)
            }),
            state.attributes.as_ref().or_else(|| {
                recovered_attribute_program
                    .as_ref()
                    .map(|(_, registry)| registry)
            }),
        ) {
            return Ok(Some(help));
        }
        let index = self.workspace_index.lock().await;
        Ok(signature_help_at(
            state,
            &index,
            &uri,
            &state.source,
            offset,
        ))
    }
}

/// Last line of defence against compiler-internal names (`SparModule<hash>Name`) reaching the editor.
mod clean_lsp {
    use spar::naming::demangle;
    use tower_lsp::lsp_types::*;

    fn markup(c: &mut HoverContents) {
        match c {
            HoverContents::Markup(m) => m.value = demangle(&m.value),
            HoverContents::Scalar(MarkedString::String(s)) => *s = demangle(s),
            HoverContents::Scalar(MarkedString::LanguageString(l)) => l.value = demangle(&l.value),
            HoverContents::Array(items) => {
                for i in items {
                    match i {
                        MarkedString::String(s) => *s = demangle(s),
                        MarkedString::LanguageString(l) => l.value = demangle(&l.value),
                    }
                }
            }
        }
    }

    pub fn hover(h: Option<Hover>) -> Option<Hover> {
        h.map(|mut h| {
            markup(&mut h.contents);
            h
        })
    }

    fn item(i: &mut CompletionItem) {
        i.label = demangle(&i.label);
        if let Some(d) = &mut i.detail {
            *d = demangle(d);
        }
        if let Some(f) = &mut i.filter_text {
            *f = demangle(f);
        }
        if let Some(t) = &mut i.insert_text {
            *t = demangle(t);
        }
        if let Some(d) = &mut i.documentation {
            match d {
                Documentation::String(s) => *s = demangle(s),
                Documentation::MarkupContent(m) => m.value = demangle(&m.value),
            }
        }
        if let Some(ld) = &mut i.label_details {
            if let Some(x) = &mut ld.detail {
                *x = demangle(x);
            }
            if let Some(x) = &mut ld.description {
                *x = demangle(x);
            }
        }
    }

    pub fn completion(r: Option<CompletionResponse>) -> Option<CompletionResponse> {
        r.map(|mut r| {
            match &mut r {
                CompletionResponse::Array(v) => v.iter_mut().for_each(item),
                CompletionResponse::List(l) => l.items.iter_mut().for_each(item),
            }
            r
        })
    }

    pub fn completion_resolve(mut i: CompletionItem) -> CompletionItem {
        item(&mut i);
        i
    }

    pub fn signature_help(s: Option<SignatureHelp>) -> Option<SignatureHelp> {
        s.map(|mut s| {
            for sig in &mut s.signatures {
                sig.label = demangle(&sig.label);
                if let Some(Documentation::MarkupContent(m)) = &mut sig.documentation {
                    m.value = demangle(&m.value);
                }
                for p in sig.parameters.iter_mut().flatten() {
                    if let ParameterLabel::Simple(l) = &mut p.label {
                        *l = demangle(l);
                    }
                }
            }
            s
        })
    }
}
