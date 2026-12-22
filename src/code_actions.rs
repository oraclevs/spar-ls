// ── Portable auto-import code actions ────────────────────────────────────────

fn lint_quick_fixes(
    state: &DocumentState,
    uri: &Url,
    range: Range,
    provided: &[Diagnostic],
) -> Vec<CodeActionOrCommand> {
    state.lints.iter().filter_map(|lint| {
        let fix = lint.fix.as_ref()?;
        if fix.span.file != 0 || fix.span.start > fix.span.end
            || state.source.get(fix.span.start..fix.span.end).is_none() {
            return None;
        }
        let diagnostic = diagnostics::lint_to_diagnostic(lint, &state.source);
        if diagnostic.range.start > range.end || range.start > diagnostic.range.end
            || !provided.iter().any(|item| item.code == diagnostic.code && item.range == diagnostic.range) {
            return None;
        }
        let edit = TextEdit {
            range: Range {
                start: byte_offset_to_lsp_position(&state.source, fix.span.start),
                end: byte_offset_to_lsp_position(&state.source, fix.span.end),
            },
            new_text: fix.replacement.clone(),
        };
        Some(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Fix {}", lint.rule),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(vec![diagnostic]),
            edit: Some(WorkspaceEdit {
                changes: Some(HashMap::from([(uri.clone(), vec![edit])])),
                ..Default::default()
            }),
            is_preferred: Some(true),
            ..Default::default()
        }))
    }).collect()
}

#[derive(Debug, Clone)]
struct AutoImportCandidate {
    symbol_id: SymbolId,
    import_path: String,
    package: bool,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "auto-import type-only metadata is inspected by editor tests"
        )
    )]
    type_only: bool,
    name: String,
}

fn relative_import_path(from_file: &std::path::Path, to_file: &std::path::Path) -> Option<String> {
    let base = from_file.parent()?.canonicalize().ok()?;
    let target = to_file.canonicalize().ok()?;
    let mut relative = target.strip_prefix(base).ok()?.to_path_buf();
    if relative.extension().and_then(|ext| ext.to_str()) != Some("spar") {
        return None;
    }
    relative.set_extension("");
    let segments = relative
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    if segments.iter().any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) {
        return None;
    }
    Some(segments.join("/"))
}

fn package_import_name(
    current_file: &std::path::Path,
    module_path: &std::path::Path,
) -> Option<String> {
    let project_dir = current_file.parent()?.ancestors().find(|directory| {
        directory
            .join(spar::package::PACKAGE_MANIFEST_FILE)
            .is_file()
    })?;
    let lockfile =
        spar::package::Lockfile::read(&project_dir.join(spar::package::PACKAGE_LOCK_FILE)).ok()?;
    let store = spar::package::PackageStore::new(spar::package::StorePaths::from_env());
    let locator = spar::package::ModuleLocator::for_root(lockfile, store);
    let target = module_path
        .canonicalize()
        .unwrap_or_else(|_| module_path.to_path_buf());

    for alias in locator.visible_import_aliases() {
        let Some(entry) = locator.resolve_import(project_dir, &alias) else {
            continue;
        };
        let entry = entry.canonicalize().unwrap_or(entry);
        if entry == target {
            return Some(alias);
        }
        let Some(root) = entry.parent() else {
            continue;
        };
        let Ok(relative) = target.strip_prefix(root) else {
            continue;
        };
        if relative.extension().and_then(|ext| ext.to_str()) != Some("spar") {
            continue;
        }
        let mut relative = relative.to_path_buf();
        relative.set_extension("");
        let suffix = relative.to_string_lossy().replace('\\', "/");
        if !suffix.is_empty() {
            return Some(format!("{alias}/{suffix}"));
        }
    }
    None
}

fn stdlib_import_name(path: &std::path::Path) -> Option<String> {
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    spar::bundled_stdlib_module_names()
        .into_iter()
        .find(|module| {
            spar::resolve_bundled_stdlib_import(module)
                .map(|candidate| candidate.canonicalize().unwrap_or(candidate) == target)
                .unwrap_or(false)
        })
}

fn auto_import_candidates(
    index: &WorkspaceIndex,
    unresolved_name: &str,
    current_uri: &Url,
    type_context: bool,
) -> Vec<AutoImportCandidate> {
    let current_path = current_uri.to_file_path().ok();
    let mut candidates = index
        .find_by_name(unresolved_name)
        .into_iter()
        .filter(|symbol| symbol.exported && !symbol.private && symbol.uri != *current_uri)
        .filter(|symbol| {
            if type_context {
                symbol.kind.is_type()
            } else {
                !symbol.kind.is_type() || symbol.kind == IndexedSymbolKind::Struct
            }
        })
        .filter_map(|symbol| {
            let module_path = symbol.uri.to_file_path().ok()?;
            let (import_path, package) = if let Some(std_name) = stdlib_import_name(&module_path) {
                (std_name, true)
            } else if let Some(package_name) =
                package_import_name(current_path.as_deref()?, &module_path)
            {
                (package_name, true)
            } else {
                (
                    relative_import_path(current_path.as_deref()?, &module_path)?,
                    false,
                )
            };
            Some(AutoImportCandidate {
                symbol_id: symbol.id.clone(),
                import_path,
                package,
                type_only: matches!(
                    symbol.kind,
                    IndexedSymbolKind::Type | IndexedSymbolKind::Enum
                ),
                name: symbol.name.clone(),
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        a.import_path
            .cmp(&b.import_path)
            .then_with(|| a.name.cmp(&b.name))
    });
    candidates.dedup_by(|a, b| a.symbol_id == b.symbol_id);
    candidates
}

fn insertion_header_offset(source: &str) -> usize {
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#!") || trimmed.is_empty() {
            offset += line.len();
        } else {
            break;
        }
    }
    offset
}

fn zero_range_at(source: &str, byte: usize) -> Range {
    let pos = byte_offset_to_lsp_position(source, byte);
    Range {
        start: pos,
        end: pos,
    }
}

fn build_import_workspace_edit(
    source: &str,
    uri: &Url,
    candidate: &AutoImportCandidate,
) -> WorkspaceEdit {
    let raw = raw_program_for_source(source);
    if let Some(program) = &raw {
        for item in &program.items {
            let TopLevelItem::Import(import) = item else {
                continue;
            };
            if import.path != candidate.import_path || import.package != candidate.package {
                continue;
            }
            let compatible = matches!(import.kind, spar::ast::ImportKind::Selective(_));
            if !compatible {
                continue;
            }
            let items = match &import.kind {
                spar::ast::ImportKind::Selective(items) => items,
                _ => continue,
            };
            if items.iter().any(|item| {
                item.name == candidate.name
                    || item.alias.as_deref() == Some(candidate.name.as_str())
            }) {
                return WorkspaceEdit::default();
            }
            let (_, statement_end) = statement_bounds(source, import.span.start);
            let body =
                &source[import.span.start.min(source.len())..statement_end.min(source.len())];
            if let Some(close_rel) = body.rfind('}') {
                let close = import.span.start + close_rel;
                let prefix = if items.is_empty() { "" } else { ", " };
                let edit = TextEdit {
                    range: zero_range_at(source, close),
                    new_text: format!("{prefix}{}", candidate.name),
                };
                return WorkspaceEdit {
                    changes: Some(HashMap::from([(uri.clone(), vec![edit])])),
                    document_changes: None,
                    change_annotations: None,
                };
            }
        }
    }

    let mut insert_at = insertion_header_offset(source);
    if let Some(program) = &raw {
        for item in &program.items {
            if let TopLevelItem::Import(import) = item {
                let (_, end) = statement_bounds(source, import.span.start);
                insert_at = insert_at.max(end);
            }
        }
    }
    let scope = if candidate.package { "pkg" } else { "mod" };
    let path = candidate.import_path.replace('/', "::");
    let mut line = format!("use {scope} {path}::{};\n", candidate.name);
    if insert_at > 0 && !source[..insert_at].ends_with('\n') {
        line.insert(0, '\n');
    }
    WorkspaceEdit {
        changes: Some(HashMap::from([(
            uri.clone(),
            vec![TextEdit {
                range: zero_range_at(source, insert_at),
                new_text: line,
            }],
        )])),
        document_changes: None,
        change_annotations: None,
    }
}

fn diagnostic_is_unresolved(diagnostic: &Diagnostic) -> bool {
    let message = diagnostic.message.to_ascii_lowercase();
    message.contains("undefined function")
        || message.contains("undefined reference")
        || message.contains("undefined type")
}

fn code_actions_for_unresolved(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    range: Range,
    diagnostics: &[Diagnostic],
) -> Vec<CodeActionOrCommand> {
    let relevant = diagnostics.iter().any(|diagnostic| {
        diagnostic_is_unresolved(diagnostic)
            && diagnostic.range.start <= range.end
            && range.start <= diagnostic.range.end
    });
    if !relevant {
        return Vec::new();
    }
    let name = word_at_position(&state.source, range.start);
    if name.is_empty() {
        return Vec::new();
    }
    let type_context = is_in_type_position(&state.source, range.start);
    let candidates = auto_import_candidates(index, &name, uri, type_context);
    let ambiguous = candidates.len() > 1;
    candidates
        .into_iter()
        .map(|candidate| {
            let edit = build_import_workspace_edit(&state.source, uri, &candidate);
            CodeActionOrCommand::CodeAction(CodeAction {
                title: format!(
                    "Import `{}` from `{}`",
                    candidate.name, candidate.import_path
                ),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: None,
                edit: Some(edit),
                command: None,
                is_preferred: Some(!ambiguous),
                disabled: None,
                data: Some(serde_json::json!({
                    "kind": "spar-auto-import",
                    "symbolId": candidate.symbol_id.0,
                    "origin": candidate.import_path,
                })),
            })
        })
        .collect()
}

/// Quick-fix for the removed `task [Name]` syntax: rewrites it to `task Name`.
fn task_bracket_quick_fixes(
    state: &DocumentState,
    uri: &Url,
    diagnostics: &[Diagnostic],
) -> Vec<CodeActionOrCommand> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.contains("task [Name] is removed"))
        .filter_map(|diagnostic| {
            let line_number = diagnostic.range.start.line;
            let line = state.source.lines().nth(line_number as usize)?;
            let task_index = line.find("task")?;
            let open = line[task_index..].find('[')? + task_index;
            let close = line[open..].find(']')? + open;
            let name = line[open + 1..close].trim();
            if name.is_empty() {
                return None;
            }
            let column = |byte: usize| line[..byte].encode_utf16().count() as u32;
            let edit = TextEdit {
                range: Range {
                    start: Position {
                        line: line_number,
                        character: column(open),
                    },
                    end: Position {
                        line: line_number,
                        character: column(close + 1),
                    },
                },
                new_text: name.to_string(),
            };
            let mut changes = HashMap::new();
            changes.insert(uri.clone(), vec![edit]);
            Some(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Remove brackets: task {name}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic.clone()]),
                edit: Some(WorkspaceEdit {
                    changes: Some(changes),
                    document_changes: None,
                    change_annotations: None,
                }),
                command: None,
                is_preferred: Some(true),
                disabled: None,
                data: None,
            }))
        })
        .collect()
}

fn derive_attribute_end(tokens: &[spar::token::SpannedToken], start: usize) -> Option<usize> {
    let mut tokens = tokens.iter().skip_while(|token| token.span.start != start);
    if !tokens.next()?.is(&spar::token::Token::HashBracket) {
        return None;
    }
    let mut depth = 1;
    for token in tokens {
        match token.token {
            spar::token::Token::LBracket => depth += 1,
            spar::token::Token::RBracket => {
                depth -= 1;
                if depth == 0 {
                    return Some(token.span.end);
                }
            }
            _ => {}
        }
    }
    None
}

fn declaration_end(tokens: &[spar::token::SpannedToken], start: usize) -> Option<usize> {
    let mut depth = 0;
    let mut closed = false;
    for token in tokens.iter().skip_while(|token| token.span.start < start) {
        match token.token {
            spar::token::Token::LBrace => depth += 1,
            spar::token::Token::RBrace if depth > 0 => {
                depth -= 1;
                closed = depth == 0;
            }
            spar::token::Token::Semicolon if closed => return Some(token.span.end),
            _ => {}
        }
    }
    None
}

fn substitute_trait_self(ty: &SparType, target: &SparType) -> SparType {
    match ty {
        SparType::Named(name) if name == "Self" => target.clone(),
        SparType::List(inner) => SparType::List(Box::new(substitute_trait_self(inner, target))),
        SparType::FixedList { element, length } => SparType::FixedList {
            element: Box::new(substitute_trait_self(element, target)),
            length: length.clone(),
        },
        SparType::Tuple(items) => SparType::Tuple(
            items
                .iter()
                .map(|item| substitute_trait_self(item, target))
                .collect(),
        ),
        SparType::Union(items) => SparType::Union(
            items
                .iter()
                .map(|item| substitute_trait_self(item, target))
                .collect(),
        ),
        SparType::Applied { name, arguments } => SparType::Applied {
            name: name.clone(),
            arguments: arguments
                .iter()
                .map(|item| substitute_trait_self(item, target))
                .collect(),
        },
        SparType::Function {
            params,
            return_type,
        } => SparType::Function {
            params: params
                .iter()
                .map(|param| spar::ast::CallableParamType {
                    name: param.name.clone(),
                    ty: substitute_trait_self(&param.ty, target),
                })
                .collect(),
            return_type: Box::new(substitute_trait_self(return_type, target)),
        },
        other => other.clone(),
    }
}

fn missing_derive_impl_quick_fixes(
    state: &DocumentState,
    uri: &Url,
    range: Range,
    diagnostics: &[Diagnostic],
) -> Vec<CodeActionOrCommand> {
    let (Some(version), Some(raw), Some(compiled)) = (
        state.version,
        raw_program_for_source(&state.source),
        state.ast.as_ref(),
    ) else {
        return Vec::new();
    };
    let Ok(tokens) = Lexer::new(&state.source).tokenize() else {
        return Vec::new();
    };
    let current_diagnostics = state.diagnostics();
    let mut actions = Vec::new();
    for diagnostic in diagnostics {
        let trait_name = diagnostic
            .message
            .strip_prefix("unknown derive `")
            .and_then(|message| message.strip_suffix('`'))
            .or_else(|| {
                diagnostic
                    .message
                    .strip_prefix("cannot derive `")
                    .and_then(|message| message.split_once('`').map(|(name, _)| name))
            });
        let Some(trait_name) = trait_name else {
            continue;
        };
        if !current_diagnostics.iter().any(|current| {
            current.message == diagnostic.message && current.range == diagnostic.range
        }) {
            continue;
        }
        let mut traits = compiled.items.iter().filter_map(|item| match item {
            TopLevelItem::Trait(decl) if decl.name == trait_name => Some(decl),
            _ => None,
        });
        let Some(trait_decl) = traits.next() else {
            continue;
        };
        if traits.next().is_some() {
            continue;
        }
        if trait_decl.methods.iter().any(|method| {
            !method.function.type_parameters.is_empty()
                || method
                    .function
                    .params
                    .iter()
                    .any(|param| param.default.is_some())
        }) {
            continue;
        }

        for item in &raw.items {
            let TopLevelItem::Struct(decl) = item else {
                continue;
            };
            let Some((attribute, entry_index)) = decl.attributes.iter()
                .filter(|attribute| attribute.name == "derive")
                .find_map(|attribute| attribute.positional.iter().position(|entry| {
                    matches!(entry, spar::ast::Expr::NamespaceRef(reference) if reference.segments.as_slice() == [trait_name])
                }).map(|index| (attribute, index))) else { continue; };
            let Some(attribute_end) = derive_attribute_end(&tokens, attribute.span.start) else {
                continue;
            };
            let attribute_range = Range::new(
                byte_offset_to_lsp_position(&state.source, attribute.span.start),
                byte_offset_to_lsp_position(&state.source, attribute_end),
            );
            if !state.errors.iter().any(|error| {
                diagnostics::error_message(error) == diagnostic.message.as_str()
                    && diagnostics::error_span(error).start == attribute.span.start
            }) || !(attribute_range.start <= range.end && range.start <= attribute_range.end)
            {
                continue;
            }
            let target = if decl.type_parameters.is_empty() {
                SparType::Named(decl.name.clone())
            } else {
                SparType::Applied {
                    name: decl.name.clone(),
                    arguments: decl
                        .type_parameters
                        .iter()
                        .map(|parameter| SparType::TypeParameter(parameter.name.clone()))
                        .collect(),
                }
            };
            if raw.items.iter().any(|item| matches!(item, TopLevelItem::Impl(implementation)
                if implementation.trait_name.as_deref() == Some(trait_name)
                    && matches!(&implementation.target,
                        SparType::Named(name) | SparType::Applied { name, .. } if name == &decl.name))) {
                continue;
            }
            let Some(struct_end) = declaration_end(&tokens, decl.span.start) else {
                continue;
            };
            let line_end = state.source[struct_end..]
                .find('\n')
                .map_or(state.source.len(), |at| struct_end + at);
            let trailing = state.source[struct_end..line_end].trim();
            let newline = if state.source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let (insert_at, prefix) = if trailing.starts_with("//") {
                ((line_end + 1).min(state.source.len()), newline.to_string())
            } else {
                (struct_end, newline.repeat(2))
            };
            let Some(entry) = attribute.positional[entry_index].span() else {
                continue;
            };
            let entry_end = entry.start + trait_name.len();
            if state.source.get(entry.start..entry_end) != Some(trait_name) {
                continue;
            }
            let (remove_start, remove_end) = if attribute.positional.len() == 1 {
                let line_start = state.source[..attribute.span.start]
                    .rfind('\n')
                    .map_or(0, |at| at + 1);
                let line_end = state.source[attribute_end..]
                    .find('\n')
                    .map(|at| attribute_end + at);
                if let Some(line_end) = line_end.filter(|end| {
                    state.source[line_start..attribute.span.start]
                        .trim()
                        .is_empty()
                        && state.source[attribute_end..*end].trim().is_empty()
                }) {
                    (line_start, line_end + 1)
                } else {
                    (attribute.span.start, attribute_end)
                }
            } else if entry_index + 1 < attribute.positional.len() {
                let next = attribute.positional[entry_index + 1]
                    .span()
                    .map(|span| span.start);
                let Some(next) = next else {
                    continue;
                };
                let Some(gap) = state.source.get(entry_end..next) else {
                    continue;
                };
                if gap.chars().filter(|ch| *ch == ',').count() != 1
                    || !gap.chars().all(|ch| ch == ',' || ch.is_whitespace())
                {
                    continue;
                }
                (entry.start, next)
            } else {
                let previous = attribute.positional[entry_index - 1].span();
                let Some(previous) = previous else {
                    continue;
                };
                let previous_end = previous.start
                    + match &attribute.positional[entry_index - 1] {
                        spar::ast::Expr::NamespaceRef(reference)
                            if reference.segments.len() == 1 =>
                        {
                            reference.segments[0].len()
                        }
                        _ => continue,
                    };
                let Some(gap) = state.source.get(previous_end..entry.start) else {
                    continue;
                };
                let Some(comma) = gap.find(',') else {
                    continue;
                };
                if !gap.chars().all(|ch| ch == ',' || ch.is_whitespace()) {
                    continue;
                }
                (previous_end + comma, entry_end)
            };
            let line_start = state.source[..decl.span.start]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            let indent = &state.source[line_start..decl.span.start];
            let indent = if indent.chars().all(char::is_whitespace) {
                indent
            } else {
                ""
            };
            let params = if decl.type_parameters.is_empty() {
                String::new()
            } else {
                format!(
                    "<{}>",
                    decl.type_parameters
                        .iter()
                        .map(|parameter| {
                            if parameter.bounds.is_empty() {
                                parameter.name.clone()
                            } else {
                                format!("{}: {}", parameter.name, parameter.bounds.join(" + "))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let mut implementation = format!(
                "{prefix}{indent}impl{params} {trait_name} for {} {{",
                format_spar_type(&target)
            );
            for method in trait_decl.methods.iter().filter(|method| !method.has_body) {
                let function = &method.function;
                let mut method_params = Vec::new();
                for (index, parameter) in function.params.iter().enumerate() {
                    if index == 0 && method.receiver.is_some() {
                        method_params.push(
                            if method
                                .receiver
                                .as_ref()
                                .is_some_and(|receiver| receiver.mutable)
                            {
                                "mut self".into()
                            } else {
                                "self".into()
                            },
                        );
                    } else {
                        method_params.push(format!(
                            "{}: {}",
                            parameter.name,
                            format_spar_type(&substitute_trait_self(&parameter.ty, &target))
                        ));
                    }
                }
                let async_prefix = if function.is_async { "async " } else { "" };
                implementation.push_str(&format!(
                    "{newline}{indent}    {async_prefix}fn {}({}) -> {} {{{newline}{indent}        panic(message: \"TODO: implement {trait_name}.{}\");{newline}{indent}    }};",
                    function.name, method_params.join(", "), format_spar_type(&substitute_trait_self(&function.ret, &target)), function.name,
                ));
            }
            implementation.push_str(&format!("{newline}{indent}}};"));
            if !state.source[insert_at..].starts_with(newline) {
                implementation.push_str(newline);
            }
            let edits = vec![
                OneOf::Left(TextEdit {
                    range: Range::new(
                        byte_offset_to_lsp_position(&state.source, remove_start),
                        byte_offset_to_lsp_position(&state.source, remove_end),
                    ),
                    new_text: String::new(),
                }),
                OneOf::Left(TextEdit {
                    range: zero_range_at(&state.source, insert_at),
                    new_text: implementation,
                }),
            ];
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Generate `impl {trait_name} for {}`", decl.name),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic.clone()]),
                edit: Some(WorkspaceEdit {
                    changes: None,
                    document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri: uri.clone(),
                            version: Some(version),
                        },
                        edits,
                    }])),
                    change_annotations: None,
                }),
                command: None,
                is_preferred: Some(true),
                disabled: None,
                data: None,
            }));
        }
    }
    actions
}

fn missing_trait_methods_quick_fixes(
    state: &DocumentState,
    uri: &Url,
    range: Range,
    requested: &[Diagnostic],
) -> Vec<CodeActionOrCommand> {
    let (Some(version), Some(raw)) = (state.version, raw_program_for_source(&state.source)) else {
        return Vec::new();
    };
    let Ok(tokens) = Lexer::new(&state.source).tokenize() else {
        return Vec::new();
    };
    let current = state.diagnostics();
    let newline = if state.source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut actions = Vec::new();
    for item in &raw.items {
        let TopLevelItem::Impl(implementation) = item else { continue };
        let Some(trait_name) = implementation.trait_name.as_deref() else { continue };
        let requirement = state
            .effective_symbols()
            .and_then(|symbols| symbols.traits.get(trait_name))
            .or_else(|| {
                state.ast.as_ref().and_then(|program| {
                    program.items.iter().find_map(|item| match item {
                        TopLevelItem::Trait(declaration) if declaration.name == trait_name => {
                            Some(declaration)
                        }
                        _ => None,
                    })
                })
            })
            .or_else(|| {
                raw.items.iter().find_map(|item| match item {
                    TopLevelItem::Trait(declaration) if declaration.name == trait_name => {
                        Some(declaration)
                    }
                    _ => None,
                })
            });
        let Some(requirement) = requirement else { continue };
        let impl_diagnostics: Vec<_> = current.iter().filter(|diagnostic| {
            let prefix = format!(
                "impl {trait_name} for {} is missing method '",
                format_spar_type(&implementation.target)
            );
            diagnostic.message.starts_with(&prefix)
        }).cloned().collect();
        let Some(end) = declaration_end(&tokens, implementation.span.start) else { continue };
        let impl_start = zero_range_at(&state.source, implementation.span.start).start;
        let impl_end = zero_range_at(&state.source, end).end;
        if impl_diagnostics.is_empty()
            || !impl_diagnostics.iter().any(|diagnostic| {
                requested.iter().any(|provided| {
                    provided.message == diagnostic.message && provided.range == diagnostic.range
                })
            })
            || range.start > impl_end
            || range.end < impl_start
        {
            continue;
        }
        let missing: HashSet<_> = impl_diagnostics.iter().filter_map(|diagnostic| {
            diagnostic.message.split_once(" is missing method '")
                .and_then(|(_, rest)| rest.strip_suffix('\''))
        }).collect();
        let methods: Vec<_> = requirement.methods.iter().filter(|method| {
            missing.contains(method.function.name.as_str())
                && !implementation.methods.iter().any(|existing| existing.function.name == method.function.name)
        }).collect();
        if methods.is_empty() { continue; }
        let Some(close) = tokens.iter().rfind(|token| token.span.start < end
            && matches!(token.token, spar::token::Token::RBrace)) else { continue };
        let brace = close.span.start;
        let line_start = state.source[..brace].rfind('\n').map_or(0, |at| at + 1);
        let leading = &state.source[line_start..brace];
        let indent = if leading.chars().all(char::is_whitespace) { leading } else { "" };
        let insert_at = if indent.is_empty() { brace } else { line_start };
        let mut text = String::new();
        if indent.is_empty() { text.push_str(newline); }
        for method in methods {
            let function = &method.function;
            let mut params = Vec::new();
            for (position, parameter) in function.params.iter().enumerate() {
                if position == 0 && method.receiver.is_some() {
                    params.push(if method.receiver.as_ref().is_some_and(|receiver| receiver.mutable) {
                        "mut self".to_string()
                    } else { "self".to_string() });
                } else {
                    params.push(format!("{}: {}", parameter.name,
                        format_spar_type(&substitute_trait_self(&parameter.ty, &implementation.target))));
                }
            }
            text.push_str(&format!(
                "{indent}    {}fn {}({}) -> {} {{{newline}{indent}        panic(message: \"TODO: implement {trait_name}.{}\");{newline}{indent}    }};{newline}",
                if function.is_async { "async " } else { "" }, function.name,
                params.join(", "), format_spar_type(&substitute_trait_self(&function.ret, &implementation.target)),
                function.name,
            ));
        }
        if indent.is_empty() { text.push_str(indent); }
        actions.push(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Generate missing trait methods for {trait_name}"),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(impl_diagnostics),
            edit: Some(WorkspaceEdit {
                changes: None,
                document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: uri.clone(), version: Some(version),
                    },
                    edits: vec![OneOf::Left(TextEdit {
                        range: zero_range_at(&state.source, insert_at), new_text: text,
                    })],
                }])),
                change_annotations: None,
            }),
            command: None,
            is_preferred: Some(true),
            disabled: None,
            data: None,
        }));
    }
    actions
}

fn inferred_declarations(state: &DocumentState) -> Vec<(Range, String)> {
    let Some(symbols) = state.symbols.as_ref().or(state.repaired_symbols.as_ref()) else {
        return Vec::new();
    };
    let Some(program) = raw_program_for_source(&state.source) else {
        return Vec::new();
    };
    let map = typed_map_of(&program, symbols, state.source.len());
    let mut declarations: Vec<_> = local_bindings(state)
        .into_iter()
        .filter_map(|binding| {
            let local = local_var_at_declaration(&program, &state.source, binding.decl_start)?;
            if local.ty.is_some() {
                return None;
            }
            let ty = inferred_local_type(local, symbols, &map)?;
            if matches!(ty, SparType::Void | SparType::Error) {
                return None;
            }
            Some((
                Range::new(
                    byte_offset_to_lsp_position(&state.source, binding.decl_start),
                    byte_offset_to_lsp_position(&state.source, binding.decl_end),
                ),
                format_spar_type(&ty),
            ))
        })
        .collect();
    for item in &program.items {
        let TopLevelItem::Var(var) = item else {
            continue;
        };
        if var.ty.is_some() {
            continue;
        }
        let Some(spar::resolver::GlobalEntry::Var { ty, .. }) = symbols.globals.get(&var.name)
        else {
            continue;
        };
        if matches!(ty, SparType::Void | SparType::Error) {
            continue;
        }
        let Some(start) = find_ident_byte(&state.source, var.span.start, &var.name) else {
            continue;
        };
        declarations.push((
            Range::new(
                byte_offset_to_lsp_position(&state.source, start),
                byte_offset_to_lsp_position(&state.source, start + var.name.len()),
            ),
            format_spar_type(ty),
        ));
    }
    declarations
}

fn inferred_type_hints(state: &DocumentState, range: Range) -> Vec<InlayHint> {
    inferred_declarations(state)
        .into_iter()
        .filter(|(name, _)| range.start <= name.end && name.end <= range.end)
        .map(|(name, ty)| InlayHint {
            position: name.end,
            label: format!(": {ty}").into(),
            kind: Some(InlayHintKind::TYPE),
            text_edits: None,
            tooltip: None,
            padding_left: Some(false),
            padding_right: Some(false),
            data: None,
        })
        .collect()
}

fn insert_explicit_type_actions(
    state: &DocumentState,
    uri: &Url,
    range: Range,
) -> Vec<CodeActionOrCommand> {
    let Some(version) = state.version else {
        return Vec::new();
    };
    inferred_declarations(state)
        .into_iter()
        .filter(|(name, _)| range.start <= name.end && name.start <= range.end)
        .map(|(name, ty)| {
            let position = name.end;
            CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Insert explicit type `: {ty}`"),
                kind: Some(CodeActionKind::REFACTOR_REWRITE),
                diagnostics: None,
                edit: Some(WorkspaceEdit {
                    changes: None,
                    document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri: uri.clone(),
                            version: Some(version),
                        },
                        edits: vec![OneOf::Left(TextEdit {
                            range: Range::new(position, position),
                            new_text: format!(": {ty}"),
                        })],
                    }])),
                    change_annotations: None,
                }),
                command: None,
                is_preferred: None,
                disabled: None,
                data: None,
            })
        })
        .collect()
}
