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
    let documentation = item.doc.or_else(|| {
        (item.kind == IntelKind::Method)
            .then(|| method_doc(&item.label))
            .flatten()
            .map(str::to_owned)
    });
    CompletionItem {
        label: item.label,
        kind: Some(kind),
        detail: item.detail,
        documentation: documentation.map(Documentation::String),
        insert_text,
        insert_text_format,
        sort_text: item.sort_text,
        ..Default::default()
    }
}

fn resolved_owner<'a>(state: &'a DocumentState, uri: &Url, owner: &'a str) -> Option<(Url, &'a str)> {
    if let Some((alias, name)) = owner.split_once("::") {
        let path = state.import_paths.get(alias)?;
        return Some((Url::from_file_path(path).ok()?, name));
    }
    if let Some(ast) = &state.ast {
        for item in &ast.items {
            if let TopLevelItem::Struct(decl) = item {
                if decl.name == owner {
                    if let Some((path, original)) = &decl.origin {
                        return Some((Url::from_file_path(path).ok()?, original));
                    }
                    return Some((uri.clone(), owner));
                }
            }
        }
    }
    // A local trait bound or native type has no struct origin in the AST.
    Some((uri.clone(), owner))
}

/// Locate `alias::Type(...)` immediately before a member dot. The names are
/// validated against the compiler's resolved import table by the caller.
fn namespaced_constructor_at_dot(source: &str, dot: usize) -> Option<(&str, &str)> {
    let bytes = source.as_bytes();
    if bytes.get(dot.wrapping_sub(1)) != Some(&b')') {
        return None;
    }
    let mut depth = 0usize;
    let mut open = None;
    for i in (0..dot).rev() {
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    open = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let mut end = open?;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let type_name = source.get(start..end)?;
    if type_name.is_empty() || start < 2 || &bytes[start - 2..start] != b"::" {
        return None;
    }
    end = start - 2;
    start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let alias = source.get(start..end)?;
    (!alias.is_empty()).then_some((alias, type_name))
}

fn indexed_method_items(index: &WorkspaceIndex, state: Option<&DocumentState>, uri: &Url, owner: &str, static_receiver: bool) -> Vec<spar::intel::IntelItem> {
    let methods = if let Some(state) = state {
        let Some((source_uri, original)) = resolved_owner(state, uri, owner) else { return Vec::new() };
        index.methods_for_owner(&source_uri, original).into_iter()
            .filter(|symbol| source_uri == *uri || !symbol.private).collect()
    } else {
        index.visible_methods_for_owner(uri, owner)
    };
    methods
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
                doc: symbol.documentation.clone(),
                sort_text: Some(format!("1_{:03}_{}", signature.params.len(), symbol.name)),
            })
        })
        .collect()
}

fn semantic_method_items(
    symbols: &SymbolTable,
    owner: &str,
    static_receiver: bool,
    allow_private: bool,
) -> Vec<spar::intel::IntelItem> {
    symbols
        .methods
        .get(owner)
        .into_iter()
        .flat_map(|methods| methods.iter())
        .filter(|(_, method)| method.has_receiver != static_receiver && (allow_private || !method.function.is_private))
        .map(|(name, method)| {
            let params = method
                .function
                .params
                .iter()
                .filter(|(param, _)| param != "self")
                .map(|(param, ty)| format!("{param}: {}", format_spar_type(ty)))
                .collect::<Vec<_>>();
            spar::intel::IntelItem {
                label: name.clone(),
                kind: spar::intel::IntelKind::Method,
                detail: Some(format!(
                    "{name}({}) -> {}",
                    params.join(", "),
                    format_spar_type(&method.function.ret)
                )),
                insert_text: name.clone(),
                doc: None,
                sort_text: Some(format!("1_{:03}_{name}", params.len())),
            }
        })
        .collect()
}

fn method_items(
    index: &WorkspaceIndex,
    state: Option<&DocumentState>,
    uri: &Url,
    symbols: &SymbolTable,
    owner: &str,
    static_receiver: bool,
) -> Vec<spar::intel::IntelItem> {
    let mut items = indexed_method_items(index, state, uri, owner, static_receiver);
    let allow_private = state
        .and_then(|state| resolved_owner(state, uri, owner))
        .is_some_and(|(source_uri, _)| source_uri == *uri);
    for item in semantic_method_items(symbols, owner, static_receiver, allow_private) {
        if !items.iter().any(|existing| existing.label == item.label) {
            items.push(item);
        }
    }
    items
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
    let extra = |owner: &str, is_static: bool| method_items(index, None, uri, symbols, owner, is_static);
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

#[cfg(test)]
mod ide_regression_tests {
    use super::*;

    #[test]
    fn inferred_result_receiver_with_trailing_semicolon_has_members() {
        let source = "struct Ticket { id: int; };\nfn make() -> Result<Ticket, string> { return ok<Ticket, string>(value: Ticket(id: 1)); };\nfn main() -> void { var ticket = make().unwrap(); ticket.; };\n";
        let offset = source.find("ticket.;").unwrap() + "ticket.".len();
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("repaired symbols");
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion");
        assert!(items.iter().any(|item| item.label == "id"), "{items:#?}");
    }

    #[test]
    fn unresolved_receiver_does_not_offer_dynamic_methods() {
        let source = "struct Tester { name: string = \"occ\"; };\nfn main() -> void {\n    var t: Tester = Tester();\n    t.toString();\n    fli.\n};";
        let offset = source.find("fli.\n").unwrap() + 4;
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let diagnostic = state.diagnostics().into_iter().find(|diagnostic| diagnostic.message.contains("member access"))
            .unwrap_or_else(|| panic!("incomplete member diagnostic: {:?}", state.diagnostics()));
        assert_eq!(diagnostic.range.start, byte_offset_to_lsp_position(source, offset - 1));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion");
        assert!(items.is_empty(), "unresolved receiver got members: {items:#?}");
    }

    #[test]
    fn fixed_list_loop_binding_has_element_methods() {
        let source = "fn main() -> void { var fixed: FixedList<int, 3> = [1, 2, 3]; for value in fixed { value. } };";
        let offset = source.find("value.").unwrap() + "value.".len();
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion");
        assert!(items.iter().any(|item| item.label == "isEven"), "{items:#?}");
    }

    #[test]
    fn edited_document_prefers_current_repaired_symbols_to_old_valid_symbols() {
        let source = "struct Tester { name: string = \"occ\"; };\nfn main() -> void { var t: Tester = Tester(); t.; };\n";
        let offset = source.find("t.;").unwrap() + 2;
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let mut state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        state.last_good_symbols = SparLanguageServer::analyze(
            "fn main() -> void { var text: string = \"123\"; };",
            std::path::Path::new("/workspace"),
        ).symbols;
        let symbols = state.effective_symbols().expect("current repaired symbols");
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion");
        assert!(items.iter().any(|item| item.label == "name"), "{items:#?}");
    }

    #[test]
    fn incomplete_tester_member_lists_fields_and_derived_trait_method() {
        let source = r#"trait Divider { fn divide(self) -> f32 { return 1.0 as f32; }; };
#[derive(Divider)] struct Tester { name: string = "occ"; };
fn main() -> void {
    var t: Tester = Tester();
    t.
};"#;
        let offset = source.find("t.\n").unwrap() + 2;
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        assert!(symbols.methods.get("Tester").is_some_and(|methods| methods.contains_key("divide")), "Tester methods: {:?}", symbols.methods.get("Tester").map(|methods| methods.keys().collect::<Vec<_>>()));
        let labels = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion")
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>();
        assert!(labels.contains(&"name".to_string()), "{labels:?}");
        assert!(labels.contains(&"divide".to_string()), "{labels:?}");
    }

    #[test]
    fn incomplete_constructor_member_lists_fields_and_derived_trait_method() {
        let source = r#"trait Divider { fn divide(self) -> f32 { return 1.0 as f32; }; };
#[derive(Divider)] struct Tester { name: string = "occ"; };
fn main() -> void {
    var t: Tester = Tester();
    Tester().
};"#;
        let offset = source.find("Tester().\n").unwrap() + "Tester().".len();
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let labels = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion")
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>();
        assert!(labels.contains(&"name".to_string()), "{labels:?}");
        assert!(labels.contains(&"divide".to_string()), "{labels:?}");
    }

    #[test]
    fn inferred_local_member_as_statement_lists_fields_and_derived_trait_method() {
        let source = r#"trait Divider { fn divide(self) -> f32 { return 1.0 as f32; }; };
#[derive(Divider)] struct Tester { name: string = "occ"; };
fn main() -> void {
    var t = Tester();
    t.
};"#;
        let offset = source.find("t.\n").unwrap() + 2;
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let labels = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri)
            .expect("member completion")
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>();
        assert!(labels.contains(&"name".to_string()), "{labels:?}");
        assert!(labels.contains(&"divide".to_string()), "{labels:?}");
    }

    #[test]
    fn private_imported_constructor_does_not_offer_members() {
        let dir = tempfile::tempdir().unwrap();
        let provider_path = dir.path().join("provider.spar");
        let main_path = dir.path().join("main.spar");
        std::fs::write(&provider_path, "struct Hidden { secret: string = \"x\"; };\n").unwrap();
        std::fs::write(&main_path, "use mod provider as provider;\nfn main() -> void {};\n").unwrap();
        let provider_uri = Url::from_file_path(&provider_path).unwrap();
        let main_uri = Url::from_file_path(&main_path).unwrap();
        let provider_state = SparLanguageServer::analyze_path(&std::fs::read_to_string(&provider_path).unwrap(), &provider_path);
        let mut state = SparLanguageServer::analyze_path(&std::fs::read_to_string(&main_path).unwrap(), &main_path);
        let entry = state.import_symbols.get("provider").and_then(|module| module.structs.get(&vec!["Hidden".to_string()])).expect("imported private symbol");
        assert!(!entry.exported);
        state.source = "use mod provider as provider;\nfn main() -> void { provider::Hidden().; };\n".into();
        state.ast = None;
        let mut index = WorkspaceIndex::default();
        index.replace_document(&provider_uri, &provider_state);
        assert!(index.constructor_for_owner(&provider_uri, "Hidden").is_some());
        let offset = state.source.find("provider::Hidden().").unwrap() + "provider::Hidden().".len();
        let items = typed_member_items_with_types(&state, offset, state.effective_symbols().unwrap(), &index, &main_uri).expect("member position");
        assert!(items.is_empty(), "private provider members leaked: {items:#?}");
    }

    #[test]
    fn same_file_private_method_remains_available_in_completion() {
        let source = "struct Tester { name: string = \"occ\"; }; impl Tester { private fn hidden(self) -> string { return self.name; }; fn shown(self) -> string { return self.name; }; }; fn main() -> void { var t: Tester = Tester(); t.; };";
        let offset = source.find("t.;").unwrap() + 2;
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri).expect("member position");
        assert!(items.iter().any(|item| item.label == "shown"), "{items:#?}");
        assert!(items.iter().any(|item| item.label == "hidden"), "same-file private method missing: {items:#?}");
    }

    #[test]
    fn trait_bound_method_survives_an_incomplete_member_expression() {
        let source = "trait Action { fn act(self) -> int; }; fn take<T: Action>(x: T) -> int { x.; return 0; };";
        let offset = source.find("x.;").unwrap() + 2;
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("recovered symbols");
        let uri = Url::parse("file:///workspace/test.spar").unwrap();
        let items = typed_member_items_with_types(&state, offset, symbols, &WorkspaceIndex::default(), &uri).expect("member position");
        assert!(items.iter().any(|item| item.label == "act"), "{items:#?}");
    }
}
