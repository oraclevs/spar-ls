// ── Compiler-derived workspace/export index ─────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SymbolId(String);

impl SymbolId {
    fn new(uri: &Url, kind: IndexedSymbolKind, semantic_path: &str, span: &Span) -> Self {
        Self(format!(
            "{}#{}:{}:{}:{}",
            uri,
            kind.as_key(),
            semantic_path,
            span.start,
            span.end
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IndexedSymbolKind {
    Variable,
    Callable,
    Function,
    Struct,
    Constructor,
    Method,
    Type,
    Enum,
    EnumVariant,
    Field,
    FunctionGroup,
    FunctionGroupMember,
    Task,
}

impl IndexedSymbolKind {
    fn as_key(self) -> &'static str {
        match self {
            Self::Variable => "variable",
            Self::Callable => "callable",
            Self::Function => "function",
            Self::Struct => "struct",
            Self::Constructor => "constructor",
            Self::Method => "method",
            Self::Type => "type",
            Self::Enum => "enum",
            Self::EnumVariant => "enum-variant",
            Self::Field => "field",
            Self::FunctionGroup => "function-group",
            Self::FunctionGroupMember => "function-group-member",
            Self::Task => "task",
        }
    }

    fn symbol_kind(self) -> SymbolKind {
        match self {
            Self::Variable => SymbolKind::VARIABLE,
            Self::Callable | Self::Function | Self::FunctionGroupMember => SymbolKind::FUNCTION,
            Self::Struct => SymbolKind::STRUCT,
            Self::Constructor => SymbolKind::CONSTRUCTOR,
            Self::Method => SymbolKind::METHOD,
            Self::Type => SymbolKind::CLASS,
            Self::Enum => SymbolKind::ENUM,
            Self::EnumVariant => SymbolKind::ENUM_MEMBER,
            Self::FunctionGroup => SymbolKind::MODULE,
            Self::Field => SymbolKind::FIELD,
            Self::Task => SymbolKind::FUNCTION,
        }
    }

    fn is_type(self) -> bool {
        matches!(self, Self::Struct | Self::Type | Self::Enum)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallableParam {
    name: String,
    ty: String,
    has_default: bool,
    default_repr: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallableArgumentStyle {
    Named,
    #[expect(dead_code, reason = "positional callable signatures are reserved for editor support")]
    Positional,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallableSignature {
    name: String,
    params: Vec<CallableParam>,
    return_type: String,
    is_async: bool,
    origin: Option<String>,
    argument_style: CallableArgumentStyle,
}

impl CallableSignature {
    fn label(&self) -> String {
        spar::intel::SignatureInfo::from(self.clone()).label()
    }
}

impl From<CallableSignature> for spar::intel::SignatureInfo {
    fn from(sig: CallableSignature) -> Self {
        spar::intel::SignatureInfo {
            name: sig.name,
            params: sig
                .params
                .into_iter()
                .map(|param| spar::intel::SignatureParam {
                    name: param.name,
                    ty: param.ty,
                    default: param.has_default.then(|| param.default_repr.unwrap_or_else(|| "…".to_string())),
                })
                .collect(),
            ret: Some(sig.return_type),
            active_param: 0,
            doc: sig.origin.map(|origin| format!("Defined in {origin}")),
            is_async: sig.is_async,
        }
    }
}

impl From<spar::intel::SignatureInfo> for CallableSignature {
    fn from(info: spar::intel::SignatureInfo) -> Self {
        CallableSignature {
            name: info.name,
            params: info
                .params
                .into_iter()
                .map(|param| CallableParam {
                    name: param.name,
                    ty: param.ty,
                    has_default: param.default.is_some(),
                    default_repr: param.default.filter(|d| d != "…"),
                })
                .collect(),
            return_type: info.ret.unwrap_or_default(),
            is_async: info.is_async,
            origin: info.doc.map(|doc| doc.strip_prefix("Defined in ").map(str::to_string).unwrap_or(doc)),
            argument_style: CallableArgumentStyle::Named,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexedMethodReceiver {
    Shared,
    Mutable,
    Static,
}

#[derive(Debug, Clone)]
struct IndexedSymbol {
    id: SymbolId,
    name: String,
    semantic_path: String,
    kind: IndexedSymbolKind,
    uri: Url,
    range: Range,
    selection_range: Range,
    container_name: Option<String>,
    exported: bool,
    private: bool,
    signature: Option<CallableSignature>,
    method_receiver: Option<IndexedMethodReceiver>,
    is_const: bool,
    detail: Option<String>,
    documentation: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct IndexedModule {
    symbols: Vec<IndexedSymbol>,
    exports: Vec<IndexedSymbol>,
    documentation: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct WorkspaceIndex {
    modules: HashMap<Url, IndexedModule>,
}

fn byte_offset_to_lsp_position(source: &str, offset: usize) -> Position {
    let clamped = source.floor_char_boundary(offset.min(source.len()));
    let mut line = 0u32;
    let mut line_start = 0usize;
    for (index, ch) in source.char_indices() {
        if index >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            line_start = index + ch.len_utf8();
        }
    }
    let character = source[line_start..clamped].encode_utf16().count() as u32;
    Position { line, character }
}

fn span_to_lsp_range(source: &str, span: &Span) -> Range {
    Range {
        start: byte_offset_to_lsp_position(source, span.start),
        end: byte_offset_to_lsp_position(source, span.end.max(span.start + 1)),
    }
}

fn signature_from_entry(
    name: &str,
    entry: &FunctionEntry,
    _source: &str,
    raw_decl: Option<&spar::ast::FunctionDecl>,
    origin: Option<String>,
) -> CallableSignature {
    spar::intel::signature::from_entry(name, entry, raw_decl, origin.map(|o| format!("Defined in {o}"))).into()
}

fn signature_from_callable_type(
    name: &str,
    ty: &spar::ast::SparType,
    _raw_decl: Option<&spar::ast::VarDecl>,
    origin: Option<String>,
) -> Option<CallableSignature> {
    let spar::ast::SparType::Function { params, return_type } = ty else {
        return None;
    };
    Some(CallableSignature {
        name: name.to_string(),
        params: params
            .iter()
            .map(|param| CallableParam {
                name: param.name.clone(),
                ty: format_spar_type(&param.ty),
                has_default: false,
                default_repr: None,
            })
            .collect(),
        return_type: format_spar_type(return_type),
        is_async: false,
        origin,
        argument_style: CallableArgumentStyle::Named,
    })
}

fn impl_owner_name(ty: &spar::ast::SparType) -> Option<String> {
    match ty {
        spar::ast::SparType::Named(name) => Some(name.clone()),
        spar::ast::SparType::Applied { name, .. } => Some(name.clone()),
        spar::ast::SparType::Str => Some("string".to_string()),
        spar::ast::SparType::Int => Some("int".to_string()),
        spar::ast::SparType::Float => Some("float".to_string()),
        spar::ast::SparType::Bool => Some("bool".to_string()),
        spar::ast::SparType::List(_) => Some("List".to_string()),
        spar::ast::SparType::InlineRecord => Some("Record".to_string()),
        _ => None,
    }
}

fn constructor_signature(
    name: &str,
    decl: &spar::ast::StructDecl,
    origin: Option<String>,
) -> CallableSignature {
    let params = decl
        .items
        .iter()
        .filter_map(|item| match item {
            spar::ast::ObjectItem::Field(field) => Some(CallableParam {
                name: field.name.clone(),
                ty: field
                    .ty
                    .as_ref()
                    .map(format_spar_type)
                    .unwrap_or_else(|| "dynamic".to_string()),
                has_default: field.value.is_some(),
                default_repr: field.value.as_ref().map(|value| match value {
                    spar::ast::FieldValue::Expr(expr) => spar::formatter::format_expression(expr),
                    spar::ast::FieldValue::Object(_) => "{ … }".to_string(),
                }),
            }),
            spar::ast::ObjectItem::Spread(_) => None,
            spar::ast::ObjectItem::MapEntry { .. } => None,
        })
        .collect();
    CallableSignature {
        name: name.to_string(),
        params,
        return_type: name.to_string(),
        is_async: false,
        origin,
        argument_style: CallableArgumentStyle::Named,
    }
}

fn raw_program_for_source(source: &str) -> Option<Program> {
    // Tolerates a half-typed statement (see `parse_with_statement_repair`).
    parse_with_statement_repair(source)
}

/// Only a `///` line (or `/** ... */` block) counts as documentation — a
/// plain `//`/`/* */` comment is an implementation note, not part of the
/// declaration's public docs, so it returns `None` rather than empty text.
fn normalize_documentation_comment(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Some(line) = trimmed.strip_prefix("///") {
        return Some(line.trim_start().to_string());
    }
    if let Some(block) = trimmed
        .strip_prefix("/**")
        .and_then(|value| value.strip_suffix("*/"))
    {
        return Some(
            block
                .lines()
                .map(|line| line.trim().trim_start_matches('*').trim_start())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string(),
        );
    }
    None
}

fn documentation_cursor(source: &str, declaration_start: usize) -> usize {
    let declaration_start = declaration_start.min(source.len());
    let line_start = source[..declaration_start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let prefix = source[line_start..declaration_start].trim();
    if prefix.is_empty() {
        return line_start;
    }
    let allowed = [
        "export", "private", "async", "struct", "fn", "function", "var", "const", "dynamic",
        "type", "enum", "schema", "task",
    ];
    if prefix
        .split_whitespace()
        .all(|word| allowed.contains(&word.trim_matches(|ch: char| !ch.is_ascii_alphabetic())))
    {
        line_start
    } else {
        declaration_start
    }
}

fn leading_documentation(source: &str, declaration_start: usize) -> Option<String> {
    let (_, comments) = spar::lexer::Lexer::new(source).tokenize_with_comments().ok()?;
    let mut cursor = documentation_cursor(source, declaration_start);
    let mut parts = Vec::new();

    for comment in comments
        .iter()
        .filter(|comment| !comment.is_trailing)
        .rev()
    {
        if comment.start >= cursor {
            continue;
        }
        let end = comment.start.saturating_add(comment.text.len()).min(source.len());
        if end > cursor {
            continue;
        }
        let gap = &source[end..cursor];
        if !gap.chars().all(char::is_whitespace) || gap.chars().filter(|ch| *ch == '\n').count() > 1 {
            break;
        }
        // A non-doc comment (plain `//` or `/* */`) breaks the block: it's
        // not part of the declaration's docs, and an earlier `///` block
        // separated from the declaration by one doesn't count either.
        let Some(text) = normalize_documentation_comment(&comment.text) else {
            break;
        };
        if !text.is_empty() {
            parts.push(text);
        }
        cursor = comment.start;
    }

    if parts.is_empty() {
        None
    } else {
        parts.reverse();
        Some(parts.join("\n"))
    }
}

impl WorkspaceIndex {
    fn replace_document(&mut self, uri: &Url, state: &DocumentState) {
        let Some(symbols) = state.effective_symbols() else {
            return;
        };
        // Index only declarations physically owned by this document. The
        // compiler symbol table also contains injected prelude/import-spliced
        // entries, which must never be advertised as exports of every file.
        // If the current source is temporarily unparsable, preserve the
        // previous last-known-good module entry instead of replacing it.
        let Some(raw_program) = raw_program_for_source(&state.source) else {
            return;
        };
        let raw_functions = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Function(function) => Some(function),
                _ => None,
            })
            .collect::<Vec<_>>();
        let raw_globals = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Var(decl) => Some((decl.name.clone(), decl.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let raw_dynamics = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Dynamic(decl) => Some(decl.name.clone()),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let raw_types = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Type(decl) => Some((decl.name.clone(), decl.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let raw_enums = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Enum(decl) => Some((decl.name.clone(), decl.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let raw_structs = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Struct(decl) => Some((decl.name.clone(), decl.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let raw_impls = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Impl(decl) => Some(decl.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let raw_groups = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::FunctionGroup(decl) => Some((decl.name.clone(), decl.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let raw_tasks = raw_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Task(decl) => Some((decl.name.clone(), decl.as_ref().clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();

        let mut module = IndexedModule {
            symbols: Vec::new(),
            exports: Vec::new(),
            documentation: spar::intel::exports::module_documentation(&state.source),
        };

        let mut push_symbol = |symbol: IndexedSymbol| {
            if symbol.exported && !symbol.private {
                module.exports.push(symbol.clone());
            }
            module.symbols.push(symbol);
        };

        for (name, entry) in &symbols.globals {
            if !raw_globals.contains_key(name) && !raw_dynamics.contains(name) {
                continue;
            }
            match entry {
                GlobalEntry::Var {
                    ty, exported, span, ..
                } => {
                    let range = span_to_lsp_range(&state.source, span);
                    let signature = signature_from_callable_type(
                        name,
                        ty,
                        raw_globals.get(name),
                        Some(uri.to_string()),
                    );
                    let kind = if signature.is_some() {
                        IndexedSymbolKind::Callable
                    } else {
                        IndexedSymbolKind::Variable
                    };
                    push_symbol(IndexedSymbol {
                        id: SymbolId::new(uri, kind, name, span),
                        name: name.clone(),
                        semantic_path: name.clone(),
                        kind,
                        uri: uri.clone(),
                        range,
                        selection_range: range,
                        container_name: None,
                        exported: *exported,
                        private: !*exported,
                        signature,
                        method_receiver: None,
                        is_const: false,
                        detail: Some(format_spar_type(ty)),
                        documentation: raw_globals
                            .get(name)
                            .and_then(|decl| leading_documentation(&state.source, decl.span.start)),
                    });
                }
                GlobalEntry::Dynamic { span, .. } => {
                    let range = span_to_lsp_range(&state.source, span);
                    push_symbol(IndexedSymbol {
                        id: SymbolId::new(uri, IndexedSymbolKind::Variable, name, span),
                        name: name.clone(),
                        semantic_path: name.clone(),
                        kind: IndexedSymbolKind::Variable,
                        uri: uri.clone(),
                        range,
                        selection_range: range,
                        container_name: None,
                        exported: false,
                        private: true,
                        signature: None,
                        method_receiver: None,
                        is_const: false,
                        detail: Some("dynamic".to_string()),
                        documentation: None,
                    });
                }
            }
        }

        for (name, entry) in &symbols.functions {
            for entry in std::iter::once(entry).chain(symbols.overloads.get(name).into_iter().flatten()) {
            let Some(raw_decl) = raw_functions.iter().copied().find(|decl| {
                decl.name == *name && decl.name_span.start == entry.span.start
            }) else { continue; };
            let range = span_to_lsp_range(&state.source, &entry.span);
            let signature = signature_from_entry(
                name,
                entry,
                &state.source,
                Some(raw_decl),
                Some(uri.to_string()),
            );
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, IndexedSymbolKind::Function, name, &entry.span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind: IndexedSymbolKind::Function,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: !entry.is_private,
                private: entry.is_private,
                signature: Some(signature.clone()),
                method_receiver: None,
                is_const: false,
                detail: Some(signature.label()),
                documentation: leading_documentation(&state.source, raw_decl.span.start),
            });
            }
        }

        for (name, entry) in &symbols.types {
            if !raw_types.contains_key(name) {
                continue;
            }
            let range = span_to_lsp_range(&state.source, &entry.span);
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, IndexedSymbolKind::Type, name, &entry.span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind: IndexedSymbolKind::Type,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: entry.exported,
                private: !entry.exported,
                signature: None,
                method_receiver: None,
                is_const: false,
                detail: Some("type".to_string()),
                documentation: raw_types
                    .get(name)
                    .and_then(|decl| leading_documentation(&state.source, decl.span.start)),
            });
        }

        for (type_name, decl) in &raw_types {
            for field in &decl.fields {
                let range = span_to_lsp_range(&state.source, &field.span);
                push_symbol(IndexedSymbol {
                    id: SymbolId::new(
                        uri,
                        IndexedSymbolKind::Field,
                        &format!("{type_name}::{}", field.name),
                        &field.span,
                    ),
                    name: field.name.clone(),
                    semantic_path: format!("{type_name}::{}", field.name),
                    kind: IndexedSymbolKind::Field,
                    uri: uri.clone(),
                    range,
                    selection_range: range,
                    container_name: Some(type_name.clone()),
                    exported: false,
                    private: false,
                    signature: None,
                    method_receiver: None,
                    is_const: false,
                    detail: Some(format_type_field_shape(&field.shape)),
                    documentation: leading_documentation(&state.source, field.span.start),
                });
            }
        }

        for (name, entry) in &symbols.enums {
            if !raw_enums.contains_key(name) {
                continue;
            }
            let range = span_to_lsp_range(&state.source, &entry.span);
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, IndexedSymbolKind::Enum, name, &entry.span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind: IndexedSymbolKind::Enum,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: entry.exported,
                private: !entry.exported,
                signature: None,
                method_receiver: None,
                is_const: false,
                detail: Some("enum".to_string()),
                documentation: raw_enums
                    .get(name)
                    .and_then(|decl| leading_documentation(&state.source, decl.span.start)),
            });
        }

        for (enum_name, decl) in &raw_enums {
            for variant in decl.variants.iter().map(|variant| &variant.name) {
                let range = ident_range_in_span(&state.source, &decl.span, variant);
                push_symbol(IndexedSymbol {
                    id: SymbolId(format!("{}#enum-variant:{enum_name}::{variant}", uri)),
                    name: variant.clone(),
                    semantic_path: format!("{enum_name}::{variant}"),
                    kind: IndexedSymbolKind::EnumVariant,
                    uri: uri.clone(),
                    range,
                    selection_range: range,
                    container_name: Some(enum_name.clone()),
                    exported: false,
                    private: false,
                    signature: None,
                    method_receiver: None,
                    is_const: false,
                    detail: Some(format!("{enum_name} variant")),
                    documentation: None,
                });
            }
        }

        for (path, entry) in &symbols.structs {
            if path.len() != 1 {
                continue;
            }
            let name = path[0].clone();
            if !raw_structs.contains_key(&name) {
                continue;
            }
            let name_span = ident_span_in(&state.source, &entry.span, &name)
                .unwrap_or_else(|| entry.span.clone());
            let range = span_to_lsp_range(&state.source, &name_span);
            let kind = IndexedSymbolKind::Struct;
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, kind, &name, &name_span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: entry.exported,
                private: entry.private,
                signature: None,
                method_receiver: None,
                is_const: false,
                detail: Some("struct".to_string()),
                documentation: raw_structs
                    .get(&name)
                    .and_then(|decl| leading_documentation(&state.source, decl.span.start)),
            });
            {
                if let Some(decl) = raw_structs.get(&name) {
                    let designated = symbols.constructor_for(&name);
                    let constructor = if let Some((method_name, method)) = designated {
                        let raw_method = raw_impls
                            .iter()
                            .filter(|implementation| impl_owner_name(&implementation.target).as_deref() == Some(name.as_str()))
                            .flat_map(|implementation| &implementation.methods)
                            .find(|candidate| candidate.function.name == method_name);
                        let mut signature = signature_from_entry(
                            &name,
                            &method.function,
                            &state.source,
                            raw_method.map(|method| &method.function),
                            Some(uri.to_string()),
                        );
                        if method.has_receiver && signature.params.first().is_some_and(|param| param.name == "self") {
                            signature.params.remove(0);
                        }
                        signature.return_type = name.clone();
                        signature
                    } else {
                        constructor_signature(&name, decl, Some(uri.to_string()))
                    };
                    push_symbol(IndexedSymbol {
                        id: SymbolId::new(
                            uri,
                            IndexedSymbolKind::Constructor,
                            &format!("{name}::constructor"),
                            &name_span,
                        ),
                        name: name.clone(),
                        semantic_path: format!("{name}::constructor"),
                        kind: IndexedSymbolKind::Constructor,
                        uri: uri.clone(),
                        range,
                        selection_range: range,
                        container_name: Some(name.clone()),
                        exported: false,
                        private: entry.private || designated.is_some_and(|(_, method)| method.function.is_private),
                        signature: Some(constructor.clone()),
                        method_receiver: None,
                        is_const: false,
                        detail: Some(constructor.label()),
                        documentation: leading_documentation(&state.source, decl.span.start),
                    });
                }
            }
        }

        for (struct_name, decl) in &raw_structs {
            for item in &decl.items {
                let spar::ast::ObjectItem::Field(field) = item else {
                    continue;
                };
                let range = span_to_lsp_range(&state.source, &field.span);
                push_symbol(IndexedSymbol {
                    id: SymbolId::new(
                        uri,
                        IndexedSymbolKind::Field,
                        &format!("{struct_name}::{}", field.name),
                        &field.span,
                    ),
                    name: field.name.clone(),
                    semantic_path: format!("{struct_name}::{}", field.name),
                    kind: IndexedSymbolKind::Field,
                    uri: uri.clone(),
                    range,
                    selection_range: range,
                    container_name: Some(struct_name.clone()),
                    exported: false,
                    private: field.is_private,
                    signature: None,
                    method_receiver: None,
                    is_const: false,
                    detail: field
                        .ty
                        .as_ref()
                        .map(format_spar_type)
                        .or_else(|| Some("field".to_string())),
                    documentation: leading_documentation(&state.source, field.span.start),
                });
            }
        }

        for decl in &raw_impls {
            let Some(owner) = impl_owner_name(&decl.target) else {
                continue;
            };
            let Some(indexed_methods) = symbols.methods.get(&owner) else {
                continue;
            };
            for method in &decl.methods {
                let Some(entry) = indexed_methods.get(&method.function.name) else {
                    continue;
                };
                let range = span_to_lsp_range(&state.source, &method.function.name_span);
                let mut signature = signature_from_entry(
                    &method.function.name,
                    &entry.function,
                    &state.source,
                    Some(&method.function),
                    Some(format!("{}::{owner}", uri)),
                );
                if entry.has_receiver
                    && signature.params.first().is_some_and(|param| param.name == "self")
                {
                    signature.params.remove(0);
                }
                signature.argument_style = CallableArgumentStyle::Named;
                let receiver = if !entry.has_receiver {
                    IndexedMethodReceiver::Static
                } else if entry.receiver_mutable {
                    IndexedMethodReceiver::Mutable
                } else {
                    IndexedMethodReceiver::Shared
                };
                push_symbol(IndexedSymbol {
                    id: SymbolId::new(
                        uri,
                        IndexedSymbolKind::Method,
                        &format!("{owner}::{}", method.function.name),
                        &method.function.name_span,
                    ),
                    name: method.function.name.clone(),
                    semantic_path: format!("{owner}::{}", method.function.name),
                    kind: IndexedSymbolKind::Method,
                    uri: uri.clone(),
                    range,
                    selection_range: range,
                    container_name: Some(owner.clone()),
                    exported: false,
                    private: method.function.is_private,
                    signature: Some(signature.clone()),
                    method_receiver: Some(receiver),
                    is_const: method.function.is_const,
                    detail: Some(signature.label()),
                    documentation: leading_documentation(&state.source, method.function.name_span.start),
                });
            }
        }

        for (name, group) in &symbols.function_groups {
            if !raw_groups.contains_key(name) {
                continue;
            }
            let range = span_to_lsp_range(&state.source, &group.span);
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, IndexedSymbolKind::FunctionGroup, name, &group.span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind: IndexedSymbolKind::FunctionGroup,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: !group.is_private,
                private: group.is_private,
                signature: None,
                method_receiver: None,
                is_const: false,
                detail: Some("function group".to_string()),
                documentation: raw_groups
                    .get(name)
                    .and_then(|decl| leading_documentation(&state.source, decl.span.start)),
            });
        }

        for (group_name, decl) in &raw_groups {
            for function in &decl.functions {
                let Some(entry) = symbols
                    .function_groups
                    .get(group_name)
                    .and_then(|group| group.functions.get(&function.name))
                else {
                    continue;
                };
                let range = span_to_lsp_range(&state.source, &function.name_span);
                let signature = signature_from_entry(
                    &function.name,
                    entry,
                    &state.source,
                    Some(function),
                    Some(format!("{}::{group_name}", uri)),
                );
                push_symbol(IndexedSymbol {
                    id: SymbolId::new(
                        uri,
                        IndexedSymbolKind::FunctionGroupMember,
                        &format!("{group_name}::{}", function.name),
                        &function.name_span,
                    ),
                    name: function.name.clone(),
                    semantic_path: format!("{group_name}::{}", function.name),
                    kind: IndexedSymbolKind::FunctionGroupMember,
                    uri: uri.clone(),
                    range,
                    selection_range: range,
                    container_name: Some(group_name.clone()),
                    exported: false,
                    private: decl.is_private || function.is_private,
                    signature: Some(signature.clone()),
                    method_receiver: None,
                    is_const: false,
                    detail: Some(signature.label()),
                    documentation: leading_documentation(&state.source, function.span.start),
                });
            }
        }

        for (name, task) in &symbols.tasks {
            if !raw_tasks.contains_key(name) {
                continue;
            }
            let range = span_to_lsp_range(&state.source, &task.name_span);
            let signature = CallableSignature {
                name: name.clone(),
                params: task
                    .params
                    .iter()
                    .map(|(name, ty)| CallableParam {
                        name: name.clone(),
                        ty: format_spar_type(ty),
                        has_default: false,
                        default_repr: None,
                    })
                    .collect(),
                return_type: "task".to_string(),
                is_async: false,
                origin: Some(uri.to_string()),
                argument_style: CallableArgumentStyle::Named,
            };
            push_symbol(IndexedSymbol {
                id: SymbolId::new(uri, IndexedSymbolKind::Task, name, &task.name_span),
                name: name.clone(),
                semantic_path: name.clone(),
                kind: IndexedSymbolKind::Task,
                uri: uri.clone(),
                range,
                selection_range: range,
                container_name: None,
                exported: true,
                private: false,
                signature: Some(signature.clone()),
                method_receiver: None,
                is_const: false,
                detail: Some(signature.label()),
                documentation: raw_tasks
                    .get(name)
                    .and_then(|decl| leading_documentation(&state.source, decl.name_span.start)),
            });
        }

        module.symbols.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.semantic_path.cmp(&b.semantic_path))
        });
        module.exports.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.semantic_path.cmp(&b.semantic_path))
        });
        self.modules.insert(uri.clone(), module);
    }

    fn remove_document(&mut self, uri: &Url) {
        self.modules.remove(uri);
    }

    #[allow(dead_code)]
    fn exports_for_uri(&self, uri: &Url) -> &[IndexedSymbol] {
        self.modules
            .get(uri)
            .map(|module| module.exports.as_slice())
            .unwrap_or(&[])
    }

    fn symbols_for_uri(&self, uri: &Url) -> &[IndexedSymbol] {
        self.modules
            .get(uri)
            .map(|module| module.symbols.as_slice())
            .unwrap_or(&[])
    }

    fn module_doc_for_uri(&self, uri: &Url) -> Option<&str> {
        self.modules.get(uri)?.documentation.as_deref()
    }

    fn constructor_for_owner(&self, uri: &Url, owner: &str) -> Option<&IndexedSymbol> {
        self.modules.get(uri)?.symbols.iter().find(|symbol| {
            symbol.kind == IndexedSymbolKind::Constructor
                && symbol.container_name.as_deref() == Some(owner)
        })
    }

    fn methods_for_owner(&self, uri: &Url, owner: &str) -> Vec<&IndexedSymbol> {
        let mut methods = self
            .modules
            .get(uri)
            .into_iter()
            .flat_map(|module| module.symbols.iter())
            .filter(|symbol| {
                symbol.kind == IndexedSymbolKind::Method
                    && symbol.container_name.as_deref() == Some(owner)
            })
            .collect::<Vec<_>>();
        methods.sort_by(|a, b| a.name.cmp(&b.name));
        methods
    }

    fn public_constructor_for_owner(&self, provider_uri: &Url, owner: &str) -> Option<&IndexedSymbol> {
        let module = self.modules.get(provider_uri)?;
        let public_owner = module.symbols.iter().any(|symbol| {
            symbol.kind == IndexedSymbolKind::Struct
                && symbol.name == owner
                && symbol.exported
                && !symbol.private
        });
        public_owner.then(|| self.constructor_for_owner(provider_uri, owner))
            .flatten()
            .filter(|constructor| !constructor.private)
    }

    fn visible_methods_for_owner(&self, current_uri: &Url, owner: &str) -> Vec<&IndexedSymbol> {
        let mut methods = self.methods_for_owner(current_uri, owner);
        for (uri, module) in &self.modules {
            if uri == current_uri {
                continue;
            }
            let exported_owner = module.symbols.iter().any(|symbol| {
                symbol.kind == IndexedSymbolKind::Struct
                    && symbol.name == owner
                    && symbol.exported
                    && !symbol.private
            });
            if !exported_owner {
                continue;
            }
            methods.extend(module.symbols.iter().filter(|symbol| {
                symbol.kind == IndexedSymbolKind::Method
                    && symbol.container_name.as_deref() == Some(owner)
                    && !symbol.private
            }));
        }
        methods.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.uri.as_str().cmp(b.uri.as_str())));
        methods.dedup_by(|a, b| a.name == b.name && a.uri == b.uri);
        methods
    }

    fn visible_callable_named(&self, current_uri: &Url, name: &str) -> Option<&IndexedSymbol> {
        // A plain top-level `fn`/`function` declaration is indexed as
        // `Function`; a closure-valued `var`/`dynamic` global is indexed as
        // `Callable` (see `replace_document`). Both are invocable by name at
        // a call site, so both must be considered here.
        let is_callable = |kind: IndexedSymbolKind| {
            matches!(kind, IndexedSymbolKind::Callable | IndexedSymbolKind::Function)
        };
        if let Some(local) = self.modules.get(current_uri).and_then(|module| {
            module
                .symbols
                .iter()
                .find(|symbol| is_callable(symbol.kind) && symbol.name == name)
        }) {
            return Some(local);
        }
        self.modules
            .values()
            .flat_map(|module| module.exports.iter())
            .find(|symbol| is_callable(symbol.kind) && symbol.name == name && !symbol.private)
    }

    fn search(&self, query: &str) -> Vec<&IndexedSymbol> {
        let needle = query.to_lowercase();
        let mut matches = self
            .modules
            .values()
            .flat_map(|module| module.symbols.iter())
            .filter(|symbol| {
                !symbol.private
                    && (needle.is_empty()
                        || symbol.name.to_lowercase().contains(&needle)
                        || symbol.semantic_path.to_lowercase().contains(&needle))
            })
            .collect::<Vec<_>>();
        matches.sort_by(|a, b| {
            let a_prefix = a.name.to_lowercase().starts_with(&needle);
            let b_prefix = b.name.to_lowercase().starts_with(&needle);
            b_prefix
                .cmp(&a_prefix)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.uri.as_str().cmp(b.uri.as_str()))
        });
        matches
    }

    fn find_by_name(&self, name: &str) -> Vec<&IndexedSymbol> {
        let mut matches = self
            .modules
            .values()
            .flat_map(|module| module.symbols.iter())
            .filter(|symbol| symbol.name == name)
            .collect::<Vec<_>>();
        matches.sort_by(|a, b| a.uri.as_str().cmp(b.uri.as_str()));
        matches
    }

    fn find_by_id(&self, id: &str) -> Option<&IndexedSymbol> {
        self.modules
            .values()
            .flat_map(|module| module.symbols.iter())
            .find(|symbol| symbol.id.0 == id)
    }
}
