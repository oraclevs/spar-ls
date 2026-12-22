// ── Callable signature help + named-argument completion ──────────────────────

/// What `spar::intel::signature` asks the workspace index about.
struct IndexHooks<'a> {
    index: &'a WorkspaceIndex,
    uri: &'a Url,
    state: &'a DocumentState,
}

fn imported_constructor_signature(
    index: &WorkspaceIndex,
    provider_uri: &Url,
    symbols: &SymbolTable,
    owner: &str,
    display_name: &str,
) -> Option<CallableSignature> {
    let struct_entry = symbols.structs.get(&vec![owner.to_string()])
        .filter(|entry| entry.exported && !entry.private)?;
    let designated = symbols.constructor_for(owner);
    if designated.is_some_and(|(_, method)| method.function.is_private) {
        return None;
    }
    let mut signature = index.public_constructor_for_owner(provider_uri, owner)
        .and_then(|symbol| symbol.signature.clone())
        .or_else(|| {
            let (_, method) = designated?;
            let mut signature = signature_from_entry(
                display_name, &method.function, "", None, Some(provider_uri.to_string()),
            );
            if method.has_receiver && signature.params.first().is_some_and(|param| param.name == "self") {
                signature.params.remove(0);
            }
            signature.return_type = display_name.to_string();
            Some(signature)
        })?;
    if designated.is_none() {
        signature.params.retain(|param| {
            struct_entry.fields.get(&param.name).is_some_and(|field| !field.is_private)
        });
    }
    signature.name = display_name.to_string();
    signature.return_type = display_name.to_string();
    Some(signature)
}

fn constructor_signature_for_visible_owner(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    owner: &str,
) -> Option<CallableSignature> {
    if let Some((alias, name)) = owner.split_once("::") {
        let provider_uri = imported_uri(state, alias)?;
        let symbols = state.effective_import_symbols().get(alias)?;
        return imported_constructor_signature(index, &provider_uri, symbols, name, name);
    }
    if let Some(local) = index.constructor_for_owner(uri, owner) {
        return local.signature.clone();
    }
    for decl in &state.spliced_import_decls {
        let original = match &decl.kind {
            spar::ast::ImportKind::Selective(items) | spar::ast::ImportKind::TypeSelective(items) =>
                items.iter().find(|item| item.alias.as_deref().unwrap_or(&item.name) == owner)
                    .map(|item| item.name.as_str()),
            spar::ast::ImportKind::Wildcard => Some(owner),
            _ => None,
        };
        let Some(original) = original else { continue };
        let Some(path) = state.spliced_import_paths.get(&decl.path) else { continue };
        let Ok(provider_uri) = Url::from_file_path(path) else { continue };
        let Some(symbols) = state.spliced_import_symbols.get(&decl.path) else { continue };
        if let Some(signature) = imported_constructor_signature(index, &provider_uri, symbols, original, owner) {
            return Some(signature);
        }
    }
    None
}

impl spar::intel::signature::SignatureHooks for IndexHooks<'_> {
    fn constructor(&self, owner: &str) -> Option<spar::intel::SignatureInfo> {
        constructor_signature_for_visible_owner(self.state, self.index, self.uri, owner).map(Into::into)
    }

    fn callable(&self, name: &str) -> Option<spar::intel::SignatureInfo> {
        self.index
            .visible_callable_named(self.uri, name)
            .and_then(|symbol| symbol.signature.clone())
            .map(Into::into)
    }

    fn method(&self, owner: &str, name: &str, static_receiver: bool) -> Option<spar::intel::SignatureInfo> {
        self.index
            .visible_methods_for_owner(self.uri, owner)
            .into_iter()
            .find(|symbol| {
                symbol.name == name
                    && matches!(
                        (static_receiver, symbol.method_receiver),
                        (true, Some(IndexedMethodReceiver::Static))
                            | (false, Some(IndexedMethodReceiver::Shared | IndexedMethodReceiver::Mutable))
                    )
            })
            .and_then(|symbol| symbol.signature.clone())
            .map(Into::into)
    }

    fn declared(&self, name: &str) -> Option<spar::intel::SignatureInfo> {
        self.index
            .symbols_for_uri(self.uri)
            .iter()
            .find(|symbol| symbol.name == name && symbol.signature.is_some())
            .and_then(|symbol| symbol.signature.clone())
            .map(Into::into)
    }
}

fn resolve_method_symbol<'a>(
    state: &DocumentState,
    index: &'a WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
    callee: &str,
) -> Option<&'a IndexedSymbol> {
    let (receiver_text, method_name) = callee.rsplit_once('.')?;
    let symbols = state.effective_symbols()?;
    let static_receiver = !receiver_text.contains('.')
        && symbols.structs.contains_key(&vec![receiver_text.to_string()]);
    let owner = if static_receiver {
        receiver_text.to_string()
    } else {
        let chain = spar::intel::signature::simple_receiver_chain(receiver_text)?;
        let scope = local_names_at(source, offset);
        let ty = type_of_chain(&chain, &scope, symbols, 0)?;
        owner_name_for_type(&ty)?.to_string()
    };
    index
        .visible_methods_for_owner(uri, &owner)
        .into_iter()
        .find(|symbol| {
            symbol.name == method_name
                && matches!(
                    (static_receiver, symbol.method_receiver),
                    (true, Some(IndexedMethodReceiver::Static))
                        | (false, Some(IndexedMethodReceiver::Shared | IndexedMethodReceiver::Mutable))
                )
        })
}

fn resolve_callable_named(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
    callee: &str,
) -> Option<CallableSignature> {
    let callee = if callee == "Self" || callee.starts_with("Self::") {
        let owner = owner_name_for_type(self_owner_at_offset(state, offset)?)?;
        format!("{owner}{}", &callee[4..])
    } else {
        callee.to_string()
    };
    if let Some(candidates) = overload_signatures(state, index, uri, &callee, offset) {
        return (candidates.len() == 1).then(|| candidates.into_iter().next()).flatten();
    }
    let hooks = IndexHooks { index, uri, state };
    let env = spar::intel::signature::SignatureEnv {
        symbols: state.effective_symbols(),
        imports: state.effective_import_symbols(),
        hooks: &hooks,
    };
    spar::intel::signature::resolve_callee(&env, source, offset, &callee).map(Into::into)
}

fn overload_signatures(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    callee: &str,
    offset: usize,
) -> Option<Vec<CallableSignature>> {
    let root = state.effective_symbols()?;
    let imported = callee.split_once("::").and_then(|(alias, name)| {
        state.effective_import_symbols().get(alias).map(|symbols| (alias, name, symbols))
    });
    let (symbols, name, owner_uri) = if root.overloads.contains_key(callee) {
        (root, callee, callee.split_once("::")
            .and_then(|(alias, _)| imported_uri(state, alias))
            .unwrap_or_else(|| uri.clone()))
    } else if let Some((alias, name, symbols)) = imported {
        (symbols, name, imported_uri(state, alias)?)
    } else {
        return None;
    };
    let others = symbols.overloads.get(name)?;
    let first = symbols.functions.get(name).or_else(|| symbols.imported_functions.get(name))?;
    let callee_offset = state.source.get(..offset.min(state.source.len()))
        .and_then(|prefix| prefix.rmatch_indices(callee).find(|(start, _)| {
            lexical_state_at(&state.source, *start) == CursorLexicalState::Code
                && state.source.get(start + callee.len()..).is_some_and(|tail| {
                    tail.trim_start().starts_with('(') || tail.trim_start().starts_with('<')
                })
        }))
        .map(|(start, _)| start + callee.len().saturating_sub(1))
        .unwrap_or(offset);
    let selected = selected_overload_span(state, callee_offset);
    let owner_source_owned = (owner_uri != *uri).then(|| owner_uri.to_file_path().ok()
        .and_then(|path| std::fs::read_to_string(path).ok())).flatten();
    let owner_source = if owner_uri == *uri { Some(state.source.as_str()) } else { owner_source_owned.as_deref() };
    let display_name = name.rsplit("::").next().unwrap_or(name);
    let candidates = std::iter::once(first).chain(others).filter(|entry| {
        selected.as_ref().is_none_or(|span| {
            entry.span.start == span.start && entry.span.end == span.end
        })
    }).map(|entry| {
        let indexed = index.symbols_for_uri(&owner_uri).iter().find(|symbol| {
            symbol.kind == IndexedSymbolKind::Function
                && symbol.name == display_name
                && owner_source.is_some_and(|source| {
                    symbol.selection_range.start == byte_offset_to_lsp_position(source, entry.span.start)
                })
        });
        indexed.and_then(|symbol| symbol.signature.clone()).unwrap_or_else(|| {
            signature_from_entry(display_name, entry, &state.source, None, Some(owner_uri.to_string()))
        })
    }).collect::<Vec<_>>();
    Some(candidates)
}

fn indexed_signature_doc<'a>(
    state: &DocumentState,
    index: &'a WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
    callee: &str,
) -> Option<&'a str> {
    if callee.contains('.') {
        return resolve_method_symbol(state, index, uri, source, offset, callee)?
            .documentation
            .as_deref();
    }
    let (owner_uri, semantic_path) = match callee.split_once("::") {
        Some((prefix, rest)) if state.import_paths.contains_key(prefix) => (
            Url::from_file_path(state.import_paths.get(prefix)?).ok()?,
            rest,
        ),
        _ => (uri.clone(), callee),
    };
    index
        .symbols_for_uri(&owner_uri)
        .iter()
        .find(|symbol| symbol.semantic_path == semantic_path && symbol.signature.is_some())
        .and_then(|symbol| symbol.documentation.as_deref())
}

fn signature_help_at(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
) -> Option<SignatureHelp> {
    let EditorContext::CallArguments { callee, supplied, active_parameter, value_of } = editor_context(source, state.ast.as_ref(), offset) else {
        return None;
    };
    let overloads = overload_signatures(state, index, uri, &callee, offset);
    let is_overload = overloads.is_some();
    let candidates = if let Some(overloads) = overloads {
        overloads.into_iter().filter(|signature| {
            supplied.iter().all(|name| signature.params.iter().any(|param| &param.name == name))
                && value_of.as_ref().is_none_or(|name| signature.params.iter().any(|param| &param.name == name))
        }).collect::<Vec<_>>()
    } else {
        vec![resolve_callable_named(state, index, uri, source, offset, &callee)?]
    };
    if candidates.is_empty() { return None; }
    let mut signatures = Vec::new();
    for candidate in candidates {
        let mut signature: spar::intel::SignatureInfo = candidate.into();
        if let Some(doc) = (!is_overload)
            .then(|| indexed_signature_doc(state, index, uri, source, offset, &callee)).flatten() {
            signature.doc = Some(match signature.doc {
                Some(origin) => format!("{doc}\n\n{origin}"),
                None => doc.to_string(),
            });
        }
        let active = spar::intel::signature::active_index(&signature.params, &supplied, active_parameter, value_of.as_deref());
        let parameters = signature.params.iter().map(|param| ParameterInformation {
            label: ParameterLabel::Simple(param.label()),
            documentation: None,
        }).collect();
        signatures.push(SignatureInformation {
            label: signature.label(),
            documentation: signature.doc.clone().map(Documentation::String),
            parameters: Some(parameters),
            active_parameter: Some(active as u32),
        });
    }
    Some(SignatureHelp {
        active_signature: (signatures.len() == 1).then_some(0),
        active_parameter: signatures.first().and_then(|signature| signature.active_parameter),
        signatures,
    })
}

fn named_parameter_items(signature: &CallableSignature, supplied: &[String]) -> Vec<CompletionItem> {
    signature
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| !supplied.contains(&param.name))
        .map(|(position, param)| CompletionItem {
            label: format!("{}:", param.name),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(if param.has_default {
                format!("{} = {}", param.ty, param.default_repr.as_deref().unwrap_or("…"))
            } else {
                param.ty.clone()
            }),
            insert_text: Some(format!("{}: ", param.name)),
            // Required parameters first, then optional, each in declared order.
            sort_text: Some(format!(
                "{}_{:03}",
                if param.has_default { "1" } else { "0" },
                position
            )),
            ..Default::default()
        })
        .collect()
}

#[cfg(test)]
fn value_items_for_type(names: &[ScopeName], expected: &str) -> Vec<CompletionItem> {
    let mut items = scope_completion_items(names);
    for item in &mut items {
        let matches = item.detail.as_deref() == Some(expected);
        item.sort_text = Some(format!("{}_{}", if matches { "0" } else { "1" }, item.label));
    }
    items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
    items
}

fn named_argument_completion_items(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
) -> Option<Vec<CompletionItem>> {
    let EditorContext::CallArguments { callee, supplied, value_of, .. } =
        editor_context(source, state.ast.as_ref(), offset)
    else {
        return None;
    };
    if value_of.is_some() {
        // Value position: general expression completion takes over (see `expected_value_type`).
        return None;
    }
    if let Some(candidates) = overload_signatures(state, index, uri, &callee, offset) {
        let mut candidates = candidates.into_iter().filter(|signature| {
            supplied.iter().all(|name| signature.params.iter().any(|param| &param.name == name))
        });
        let first = candidates.next()?;
        let mut items = named_parameter_items(&first, &supplied);
        for candidate in candidates {
            let names = named_parameter_items(&candidate, &supplied);
            items.retain_mut(|item| {
                let Some(other) = names.iter().find(|other| other.label == item.label) else {
                    return false;
                };
                if item.detail != other.detail { item.detail = None; }
                true
            });
        }
        return Some(items);
    }
    let signature = resolve_callable_named(state, index, uri, source, offset, &callee)?;
    (signature.argument_style == CallableArgumentStyle::Named)
        .then(|| named_parameter_items(&signature, &supplied))
}

/// In `f(param: |)`, the declared type of `param`, used to rank matching locals first.
fn expected_value_type(
    state: &DocumentState,
    index: &WorkspaceIndex,
    uri: &Url,
    source: &str,
    offset: usize,
) -> Option<String> {
    let EditorContext::CallArguments { callee, value_of: Some(param_name), .. } =
        editor_context(source, state.ast.as_ref(), offset)
    else {
        return None;
    };
    let signature = if let Some(candidates) = overload_signatures(state, index, uri, &callee, offset) {
        let mut candidates = candidates.into_iter();
        let first = candidates.next()?;
        let expected = first.params.iter().find(|param| param.name == param_name)?.ty.clone();
        candidates.all(|signature| signature.params.iter().any(|param| param.name == param_name && param.ty == expected)).then_some(first)?
    } else {
        resolve_callable_named(state, index, uri, source, offset, &callee)?
    };
    if signature.argument_style != CallableArgumentStyle::Named {
        return None;
    }
    signature.params.into_iter().find(|param| param.name == param_name).map(|param| param.ty)
}
