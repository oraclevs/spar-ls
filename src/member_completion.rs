// ── Type-aware `receiver.` completion ────────────────────────────────────────
//
// The logic lives in `spar::intel::member`; this file adapts it to LSP items and
// supplies the one thing only the language server knows: methods from the
// workspace index.

fn owner_name_for_type(ty: &SparType) -> Option<&str> {
    spar::semantics::owner_name_for_type(ty)
}

fn completion_item_from_intel(item: spar::intel::IntelItem) -> CompletionItem {
    use spar::intel::IntelKind;
    let kind = match item.kind {
        IntelKind::Function => CompletionItemKind::FUNCTION,
        IntelKind::Method => CompletionItemKind::METHOD,
        IntelKind::Variable => CompletionItemKind::VARIABLE,
        IntelKind::Field => CompletionItemKind::FIELD,
        IntelKind::Struct => CompletionItemKind::STRUCT,
        IntelKind::Enum => CompletionItemKind::ENUM,
        IntelKind::EnumMember => CompletionItemKind::ENUM_MEMBER,
        IntelKind::Type => CompletionItemKind::CLASS,
        IntelKind::Keyword => CompletionItemKind::KEYWORD,
        IntelKind::Parameter => CompletionItemKind::VARIABLE,
        IntelKind::Module => CompletionItemKind::MODULE,
    };
    // An empty insert text means "insert the label": the editor gets no override.
    let insert_text = (!item.insert_text.is_empty()).then(|| item.insert_text.clone());
    let insert_text_format = match item.kind {
        IntelKind::Function | IntelKind::Method => {
            insert_text.is_some().then_some(InsertTextFormat::PLAIN_TEXT)
        }
        // payload variants insert `Name(field: $1, ...)` with tab stops
        IntelKind::EnumMember => insert_text.is_some().then_some(InsertTextFormat::SNIPPET),
        _ => None,
    };
    CompletionItem {
        label: item.label,
        kind: Some(kind),
        detail: item.detail,
        documentation: item.doc.map(Documentation::String),
        insert_text,
        insert_text_format,
        sort_text: item.sort_text,
        ..Default::default()
    }
}

fn indexed_method_items(index: &WorkspaceIndex, uri: &Url, owner: &str, static_receiver: bool) -> Vec<spar::intel::IntelItem> {
    index
        .visible_methods_for_owner(uri, owner)
        .into_iter()
        .filter(|symbol| {
            matches!(
                (static_receiver, symbol.method_receiver),
                (true, Some(IndexedMethodReceiver::Static))
                    | (false, Some(IndexedMethodReceiver::Shared | IndexedMethodReceiver::Mutable))
            )
        })
        .filter_map(|symbol| {
            let signature = symbol.signature.as_ref()?;
            Some(spar::intel::IntelItem {
                label: symbol.name.clone(),
                kind: spar::intel::IntelKind::Method,
                detail: Some(signature.label()),
                insert_text: symbol.name.clone(),
                doc: None,
                sort_text: Some(format!("1_{:03}_{}", signature.params.len(), symbol.name)),
            })
        })
        .collect()
}

/// Completion after `receiver.` (or `receiver.par|`). `Some(items)` means the
/// cursor is in a member-access position and these are the members, possibly
/// none: callers must not fall back to general expression completion. `None`
/// means this is not a member access.
#[cfg(test)]
fn typed_member_items_indexed(
    source: &str,
    offset: usize,
    symbols: &SymbolTable,
    index: &WorkspaceIndex,
    uri: &Url,
) -> Option<Vec<CompletionItem>> {
    let ast = || None;
    let extra = |owner: &str, is_static: bool| indexed_method_items(index, uri, owner, is_static);
    let env = spar::intel::member::MemberEnv { symbols, ast: &ast, extra_methods: &extra };
    spar::intel::member::typed_members_indexed(source, offset, &env)
        .map(|items| items.into_iter().map(completion_item_from_intel).collect())
}

#[cfg(test)]
fn typed_member_items(source: &str, offset: usize, symbols: &SymbolTable) -> Option<Vec<CompletionItem>> {
    let index = WorkspaceIndex::default();
    let uri = Url::parse("file:///__spar_ls_member_completion__.spar").ok()?;
    typed_member_items_indexed(source, offset, symbols, &index, &uri)
}
