// ── Callable signature help + named-argument completion ──────────────────────

fn signature_from_resolved_entry(
    name: &str,
    entry: &FunctionEntry,
    origin: Option<String>,
) -> CallableSignature {
    signature_from_entry(name, entry, "", None, origin)
}

fn signature_from_semantic_callable(
    callable: spar::SemanticCallable,
    origin: Option<String>,
) -> CallableSignature {
    spar::intel::signature::from_semantic(callable, origin.map(|o| format!("Defined in {o}"))).into()
}

/// What `spar::intel::signature` asks the workspace index about.
struct IndexHooks<'a> {
    index: &'a WorkspaceIndex,
    uri: &'a Url,
}

impl spar::intel::signature::SignatureHooks for IndexHooks<'_> {
    fn constructor(&self, owner: &str) -> Option<spar::intel::SignatureInfo> {
        self.index
            .visible_constructor_for_owner(self.uri, owner)
            .and_then(|symbol| symbol.signature.clone())
            .map(Into::into)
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
        && symbols.structs.get(&vec![receiver_text.to_string()]).is_some();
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
    let hooks = IndexHooks { index, uri };
    let env = spar::intel::signature::SignatureEnv {
        symbols: state.effective_symbols(),
        imports: state.effective_import_symbols(),
        hooks: &hooks,
    };
    spar::intel::signature::resolve_callee(&env, source, offset, callee).map(Into::into)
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
    let signature: spar::intel::SignatureInfo =
        resolve_callable_named(state, index, uri, source, offset, &callee)?.into();
    let active = spar::intel::signature::active_index(&signature.params, &supplied, active_parameter, value_of.as_deref());
    let parameters = signature.params.iter().map(|param| ParameterInformation {
        label: ParameterLabel::Simple(param.label()),
        documentation: None,
    }).collect();
    Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label: signature.label(),
            documentation: signature.doc.clone().map(Documentation::String),
            parameters: Some(parameters),
            active_parameter: Some(active as u32),
        }],
        active_signature: Some(0),
        active_parameter: Some(active as u32),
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
    let signature = resolve_callable_named(state, index, uri, source, offset, &callee)?;
    if signature.argument_style != CallableArgumentStyle::Named {
        return None;
    }
    if value_of.is_some() {
        // Value position: general expression completion takes over (see `expected_value_type`).
        return None;
    }
    Some(named_parameter_items(&signature, &supplied))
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
    let signature = resolve_callable_named(state, index, uri, source, offset, &callee)?;
    if signature.argument_style != CallableArgumentStyle::Named {
        return None;
    }
    signature.params.into_iter().find(|param| param.name == param_name).map(|param| param.ty)
}
