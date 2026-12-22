use super::*;

async fn wait_for_document_version(server: &SparLanguageServer, uri: &Url, version: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if server
                .documents
                .lock()
                .await
                .get(uri)
                .and_then(|state| state.version)
                == Some(version)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("document analysis reached requested version");
}

#[tokio::test]
async fn completion_after_did_change_reads_the_new_buffer_immediately() {
    let uri = Url::parse("file:///workspace/immediate.spar").unwrap();
    let before = "enum Mode { A, B }; var current: Mode = Mode::A;";
    let after = "// added line\nenum Mode { A, B }; var current: Mode = Mode::";
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::from([(
            uri.clone(),
            SparLanguageServer::analyze(before, std::path::Path::new("/workspace")),
        )]))),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: after.into(),
            }],
        })
        .await;
    {
        let docs = server.documents.lock().await;
        let state = docs.get(&uri).unwrap();
        assert_eq!(state.source, after);
        assert!(state.ast.is_none());
    }
    let response = server
        .completion_raw(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: byte_offset_to_lsp_position(after, after.len()),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        })
        .await
        .unwrap()
        .unwrap();
    let CompletionResponse::Array(items) = response else {
        panic!("expected completion array");
    };
    assert!(items.iter().any(|item| item.label == "A"), "{items:?}");
    assert!(items.iter().any(|item| item.label == "B"), "{items:?}");
    wait_for_document_version(server, &uri, 2).await;
}

async fn hover_text(
    server: &SparLanguageServer,
    uri: &Url,
    source: &str,
    needle: &str,
) -> Option<String> {
    let byte = source.find(needle)? + needle.len() - 1;
    let position = byte_offset_to_lsp_position(source, byte);
    let hover = server
        .hover_raw(HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position,
            },
            work_done_progress_params: Default::default(),
        })
        .await
        .ok()??;
    match hover.contents {
        HoverContents::Markup(markup) => Some(markup.value),
        _ => None,
    }
}

#[tokio::test]
async fn local_identifier_hover_names_the_symbol() {
    let source = "fn main() -> int { var total: int = 1 + 2; return total; };";
    let uri = Url::parse("file:///workspace/hover.spar").unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    server.documents.lock().await.insert(
        uri.clone(),
        SparLanguageServer::analyze(source, std::path::Path::new("/workspace")),
    );
    let hover = hover_text(server, &uri, source, "return total")
        .await
        .expect("local hover");
    assert!(hover.contains("total"), "{hover}");
    assert!(!hover.contains("(expression)"), "{hover}");
}

#[tokio::test]
async fn hover_uses_current_field_identity_and_ignores_comments_after_edits() {
    let uri = Url::parse("file:///workspace/hover.spar").unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let before = "struct First { value: int; }; struct Second { value: string; }; fn read(item: Second) -> string { return item.value; };";
    server.documents.lock().await.insert(
        uri.clone(),
        SparLanguageServer::analyze(before, std::path::Path::new("/workspace")),
    );
    let hover = hover_text(server, &uri, before, "item.value")
        .await
        .expect("field hover");
    assert!(hover.contains("Second.value: string"), "{hover}");

    let after = "struct First { value: int; }; struct Second { title: string; }; fn read(item: Second) -> string { return item.title; }; // value\n/* value */";
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![
                TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: before.replace("string; };", "bool; };"),
                },
                TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: after.to_string(),
                },
            ],
        })
        .await;
    wait_for_document_version(server, &uri, 2).await;
    let hover = hover_text(server, &uri, after, "item.title")
        .await
        .expect("edited field hover");
    assert!(hover.contains("Second.title: string"), "{hover}");
    assert!(hover_text(server, &uri, after, "// value").await.is_none());
    assert!(hover_text(server, &uri, after, "/* value").await.is_none());

    let unresolved =
        "struct First { value: int; }; var value: int = 1; fn read() -> void { missing.value; };";
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 3,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: unresolved.to_string(),
            }],
        })
        .await;
    wait_for_document_version(server, &uri, 3).await;
    assert!(hover_text(server, &uri, unresolved, "missing.value")
        .await
        .is_none());
}

#[test]
fn inferred_local_hover_shows_compiler_type() {
    let source = "fn count() -> int { var local = 100; var derived = local + 2; return derived; };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let pos = byte_offset_to_lsp_position(source, source.rfind("local").unwrap());
    let hover = local_binding_hover_at(&state, pos).expect("local hover");
    assert!(hover.contains("local: int"), "{hover}");
    let pos = byte_offset_to_lsp_position(source, source.rfind("derived").unwrap());
    let hover = local_binding_hover_at(&state, pos).expect("derived hover");
    assert!(hover.contains("derived: int"), "{hover}");
}

#[tokio::test]
async fn inferred_type_hints_and_explicit_type_action_use_current_document_version() {
    let uri = Url::parse("file:///workspace/types.spar").unwrap();
    let source = "fn demo() -> int { var note = \"🦀\"; var values = [1, 2]; var typed: int = 3; if note == \"🦀\" { return values[0] + typed; } return 0; };";
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let mut state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    state.version = Some(12);
    server.documents.lock().await.insert(uri.clone(), state);

    let hints = server
        .inlay_hint(InlayHintParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range::new(Position::new(0, 0), Position::new(0, u32::MAX)),
            work_done_progress_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hints.len(), 2, "{hints:#?}");
    assert!(hints
        .iter()
        .all(|hint| hint.kind == Some(InlayHintKind::TYPE) && hint.text_edits.is_none()));
    assert!(hints
        .iter()
        .any(|hint| matches!(&hint.label, InlayHintLabel::String(label) if label == ": string")));
    assert!(hints.iter().any(
        |hint| matches!(&hint.label, InlayHintLabel::String(label) if label == ": List<int>")
    ));
    let values_end = source.find("values").unwrap() + "values".len();
    let values_position = byte_offset_to_lsp_position(source, values_end);
    assert!(hints.iter().any(|hint| hint.position == values_position));

    let actions = server
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range::new(values_position, values_position),
            context: CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actions.len(), 1, "{actions:#?}");
    let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
        panic!("expected code action")
    };
    let DocumentChanges::Edits(edits) = action
        .edit
        .as_ref()
        .unwrap()
        .document_changes
        .as_ref()
        .unwrap()
    else {
        panic!("expected versioned document edit")
    };
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].text_document.version, Some(12));
    let OneOf::Left(edit) = &edits[0].edits[0] else {
        panic!("expected text edit")
    };
    assert_eq!(edit.range, Range::new(values_position, values_position));
    assert_eq!(edit.new_text, ": List<int>");
    let mut updated = source.to_string();
    updated.insert_str(
        lsp_pos_to_byte_offset(source, edit.range.start),
        &edit.new_text,
    );
    let checked = SparLanguageServer::analyze(&updated, std::path::Path::new("/workspace"));
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);

    let typed = byte_offset_to_lsp_position(source, source.find("typed:").unwrap());
    let typed_actions = server
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri },
            range: Range::new(typed, typed),
            context: CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    assert!(typed_actions.is_none());
}

#[tokio::test]
async fn inferred_module_hints_actions_and_hover_follow_document_edits() {
    let uri = Url::parse("file:///workspace/module-types.spar").unwrap();
    let source = "/* 🦀 */ var count = 100;\nexport var total = count;\nvar typed: int = 3;\n";
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let mut state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    state.version = Some(12);
    server.documents.lock().await.insert(uri.clone(), state);

    let range = Range::new(Position::new(0, 0), Position::new(3, 0));
    let hints = server
        .inlay_hint(InlayHintParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range,
            work_done_progress_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hints.len(), 2, "{hints:#?}");
    let total_end = source.find("total").unwrap() + "total".len();
    let total_pos = byte_offset_to_lsp_position(source, total_end);
    assert!(hints.iter().any(|hint| hint.position == total_pos
        && matches!(&hint.label, InlayHintLabel::String(label) if label == ": int")));
    assert!(hover_text(server, &uri, source, "total")
        .await
        .unwrap()
        .contains("int"));

    let actions = server
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range::new(total_pos, total_pos),
            context: CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
        panic!("expected action")
    };
    let DocumentChanges::Edits(edits) = action
        .edit
        .as_ref()
        .unwrap()
        .document_changes
        .as_ref()
        .unwrap()
    else {
        panic!("expected versioned edit")
    };
    assert_eq!(edits[0].text_document.version, Some(12));
    let OneOf::Left(edit) = &edits[0].edits[0] else {
        panic!("expected text edit")
    };
    assert_eq!(edit.range, Range::new(total_pos, total_pos));
    assert_eq!(edit.new_text, ": int");

    let changed = source.replace("100", "\"ready\"");
    let mut state = SparLanguageServer::analyze(&changed, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    state.version = Some(13);
    server.documents.lock().await.insert(uri.clone(), state);
    let hints = server
        .inlay_hint(InlayHintParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range,
            work_done_progress_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    assert!(hints
        .iter()
        .any(|hint| matches!(&hint.label, InlayHintLabel::String(label) if label == ": string")));
    assert!(hover_text(server, &uri, &changed, "total")
        .await
        .unwrap()
        .contains("string"));
    let total_end = changed.find("total").unwrap() + "total".len();
    let total_pos = byte_offset_to_lsp_position(&changed, total_end);
    let actions = server
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri },
            range: Range::new(total_pos, total_pos),
            context: CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
        panic!("expected action")
    };
    let DocumentChanges::Edits(edits) = action
        .edit
        .as_ref()
        .unwrap()
        .document_changes
        .as_ref()
        .unwrap()
    else {
        panic!("expected versioned edit")
    };
    assert_eq!(edits[0].text_document.version, Some(13));
    let OneOf::Left(edit) = &edits[0].edits[0] else {
        panic!("expected text edit")
    };
    assert_eq!(edit.new_text, ": string");
}

#[test]
fn inferred_module_hints_use_canonical_generic_and_union_types() {
    let source = "var values = [1, 2]; var choice: int | string = 1; var selected = choice;";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let declarations = inferred_declarations(&state);
    assert_eq!(declarations.len(), 2, "{declarations:#?}");
    assert!(declarations.iter().any(|(_, ty)| ty == "List<int>"));
    assert!(declarations.iter().any(|(_, ty)| ty == "int | string"));
}

#[test]
fn inferred_module_hints_use_aliased_imported_global_types() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider.spar");
    let source = "use mod provider as p; var total = p::count + 2;";
    for declaration in ["export var count: int = 40;", "export var count = 40;"] {
        std::fs::write(&provider, declaration).unwrap();
        let state = SparLanguageServer::analyze(source, root.path());
        assert!(state.errors.is_empty(), "{:#?}", state.errors);
        let declarations = inferred_declarations(&state);
        assert_eq!(declarations.len(), 1, "{declarations:#?}");
        assert_eq!(declarations[0].1, "int");
    }
}

#[tokio::test]
async fn run_code_lens_targets_own_valid_main_and_never_offers_debug() {
    let uri = Url::parse("file:///workspace/entry.spar").unwrap();
    let source = "/* 🦀 */ export fn main() -> int { return 0; };";
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    server.documents.lock().await.insert(
        uri.clone(),
        SparLanguageServer::analyze(source, std::path::Path::new("/workspace")),
    );
    let lenses = server
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lenses.len(), 1, "only Run should be offered");
    let main_start = source.find("main").unwrap();
    assert_eq!(
        lenses[0].range,
        Range::new(
            byte_offset_to_lsp_position(source, main_start),
            byte_offset_to_lsp_position(source, main_start + "main".len()),
        )
    );
    let command = lenses[0].command.as_ref().unwrap();
    assert_eq!(command.title, "Run");
    assert_eq!(command.command, "spar.execFile");
    assert_eq!(
        command.arguments.as_ref().unwrap(),
        &vec![serde_json::json!(uri.as_str())]
    );

    for invalid in [
        "fn helper() -> int { return 0; };",
        "private fn main() -> int { return 0; };",
        "fn main(value: int) -> int { return value; };",
        "fn main() -> string { return \"no\"; };",
    ] {
        let state = SparLanguageServer::analyze(invalid, std::path::Path::new("/workspace"));
        assert!(run_code_lenses(&state, &uri).is_empty(), "{invalid}");
    }
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(run_code_lenses(&state, &Url::parse("untitled:entry.spar").unwrap()).is_empty());
}

#[test]
fn scope_local_hover_and_definition_follow_nested_scope_binding() {
    let source =
        "fn main() -> int { var result = scope { var inner: int = 5; inner }; return result; };";
    let uri = Url::parse("file:///workspace/scope.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let usage = source.rfind("inner").unwrap();
    let position = byte_offset_to_lsp_position(source, usage);
    let hover = local_binding_hover_at(&state, position).expect("scope local hover");
    assert!(hover.contains("inner: int"), "{hover}");
    let definition = definition_at(&uri, &state, position).expect("scope local definition");
    let declaration = source.find("inner").unwrap();
    assert_eq!(
        definition.range,
        Range::new(
            byte_offset_to_lsp_position(source, declaration),
            byte_offset_to_lsp_position(source, declaration + "inner".len()),
        )
    );
    let index = WorkspaceIndex::default();
    let target = semantic_target_at(&uri, &state, position, &index).expect("scope local target");
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(occurrences.len(), 2, "declaration and use: {occurrences:?}");
}

#[test]
fn field_navigation_and_rename_do_not_target_same_named_local() {
    let source = "struct Pair { value: int; }; fn read(pair: Pair) -> int { var value: int = 1; return pair.value + value; };";
    let uri = Url::parse("file:///workspace/field.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let index = WorkspaceIndex::default();
    let field_usage = source.find("pair.value").unwrap() + "pair.".len();
    let field_pos = byte_offset_to_lsp_position(source, field_usage);
    let field_decl = source.find("value: int").unwrap();
    let local_decl = source.rfind("value: int").unwrap();
    let definition = definition_at(&uri, &state, field_pos).expect("field definition");
    assert_eq!(
        definition.range.start,
        byte_offset_to_lsp_position(source, field_decl)
    );
    let target = semantic_target_at(&uri, &state, field_pos, &index).expect("field target");
    assert!(target.local_decl_byte.is_none());
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert!(occurrences.iter().all(|occurrence| {
        occurrence.range.start != byte_offset_to_lsp_position(source, local_decl)
    }));
    let rename = prepare_rename_at(&uri, &state, field_pos, &index, None);
    assert!(rename.is_some(), "field rename should remain available");
}

#[test]
fn comment_words_cannot_start_navigation_or_rename() {
    let source = "fn read() -> int { var count: int = 1; // count\n /* count */ return count; };";
    let uri = Url::parse("file:///workspace/comments.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let index = WorkspaceIndex::default();
    for comment in ["// count", "/* count"] {
        let byte = source.find(comment).unwrap() + comment.len() - "count".len();
        let pos = byte_offset_to_lsp_position(source, byte);
        assert!(definition_at(&uri, &state, pos).is_none(), "{comment}");
        assert!(
            semantic_target_at(&uri, &state, pos, &index).is_none(),
            "{comment}"
        );
        assert!(
            prepare_rename_at(&uri, &state, pos, &index, None).is_none(),
            "{comment}"
        );
    }
}

#[test]
fn qualified_attribute_options_use_imported_compiler_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("metadata.spar"),
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };",
    )
    .unwrap();
    let source =
        "use mod metadata as md; #[md::Route(path:\"/\")] fn ready() -> int { return 1; };";
    let state = SparLanguageServer::analyze(source, root.path());
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let prefix = "#[md::Route(";
    let options = attribute_intelligence::attribute_completion_items_with_registry(
        prefix,
        prefix.len(),
        state.ast.as_ref(),
        state.attributes.as_ref(),
    )
    .unwrap();
    assert!(options.iter().any(|item| item.label == "path"));
    let offset = source.find("md::Route").unwrap() + 4;
    let hover = attribute_intelligence::attribute_hover_at_with_registry(
        source,
        offset,
        state.ast.as_ref(),
        state.attributes.as_ref(),
    )
    .unwrap();
    assert!(hover.contains("path: string"), "{hover}");
    let consumer_uri = Url::from_file_path(root.path().join("main.spar")).unwrap();
    let provider_uri = Url::from_file_path(root.path().join("metadata.spar")).unwrap();
    let use_site = position_of(source, "md::Route", 5);
    let definition = definition_at(&consumer_uri, &state, use_site).unwrap();
    assert_eq!(definition.uri, provider_uri);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&consumer_uri, &state);
    let target = semantic_target_at(&consumer_uri, &state, use_site, &index).unwrap();
    assert_eq!(target.declaration.uri, provider_uri);
    assert!(
        prepare_rename_at(&consumer_uri, &state, use_site, &index, Some(root.path())).is_some()
    );
    let uses = semantic_occurrences_in_document(&consumer_uri, &state, &target, &index);
    assert_eq!(uses.len(), 1, "{uses:#?}");
}

#[test]
fn imported_decorator_options_use_compiler_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("provider.spar"),
        "#[decorator] export fn add(base: i32 = 2i32, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };",
    ).unwrap();
    let source = "use mod provider as p; #[decorator(p::add(base: 3i32))] fn run(value: i32) -> i32 { return value; };";
    let state = SparLanguageServer::analyze(source, root.path());
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let prefix = "#[decorator(p::add(";
    let options = attribute_intelligence::attribute_completion_items_with_registry(
        prefix,
        prefix.len(),
        state.ast.as_ref(),
        state.attributes.as_ref(),
    )
    .unwrap();
    assert!(options.iter().any(|item| item.label == "base"));
    assert!(!options.iter().any(|item| item.label == "next"));
}

#[test]
fn trait_symbols_and_methods_come_from_compiler_metadata() {
    let source = "trait Describe { fn describe(self) -> string; }; struct User { name: string; }; impl Describe for User { fn describe(self) -> string { return self.name; }; };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state
        .effective_symbols()
        .expect("trait source should check");
    assert!(symbols.traits.contains_key("Describe"));
    assert!(symbols.lookup_method("User", "describe").is_some());
    let outline = document_symbols(&state);
    let trait_symbol = outline
        .iter()
        .find(|symbol| symbol.name == "Describe")
        .expect("trait outline symbol");
    assert_eq!(trait_symbol.kind, SymbolKind::INTERFACE);
    assert!(trait_symbol
        .children
        .as_ref()
        .is_some_and(|children| children.iter().any(|child| child.name == "describe")));
}

#[test]
fn unified_struct_declaration_completion_only_offers_static_methods() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source = "struct Item { value: int; }; impl Item { fn create() -> Item { return Item(value: 1); }; fn read(self) -> int { return self.value; }; };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let items =
        typed_member_items_indexed("Item.", 5, state.effective_symbols().unwrap(), &index, &uri)
            .unwrap();
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["create"]);
}

#[test]
fn unified_struct_generic_constructor_signature_substitutes_fields() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let declaration = "struct Box<T> { value: T; label: string = \"\"; };";
    let state = SparLanguageServer::analyze(declaration, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let source = "Box<int>(value: 1, ";
    let help = signature_help_at(&state, &index, &uri, source, source.len())
        .expect("generic constructor signature");
    assert!(
        help.signatures[0].label.contains("value: int"),
        "{}",
        help.signatures[0].label
    );
    assert!(help.signatures[0].label.contains("label: string ="));
    let items = named_argument_completion_items(&state, &index, &uri, "Box<int>(", 9).unwrap();
    assert_eq!(items[0].label, "value:");
}

#[test]
fn unified_struct_option_field_without_default_is_required_in_editor() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(
        "struct Item { value: Option<int>; };",
        std::path::Path::new("/workspace"),
    );
    let semantic = state.semantic_snapshot().unwrap();
    let fields = semantic.fields_for_type(&spar::ast::SparType::Named("Item".into()));
    assert_eq!(fields.len(), 1);
    assert!(!fields[0].has_default);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    for source in ["struct Box<", "Box<int>(value:", "Item(value:"] {
        let _ = signature_help_at(&state, &index, &uri, source, source.len());
    }
}

#[test]
fn minimal_client_support_does_not_assume_optional_resolve_features() {
    let params = InitializeParams::default();
    let support = ClientFeatureSupport::from_initialize(&params);
    assert!(!support.completion_resolve_documentation);
    assert!(!support.hierarchical_document_symbols);
    assert!(!support.workspace_symbol_resolve);
    assert!(!support.code_action_resolve);
    assert!(!support.watched_files_dynamic_registration);
}

#[test]
fn rich_client_support_detects_standard_lsp_optional_capabilities() {
    let capabilities = serde_json::json!({
        "textDocument": {
            "completion": {
                "completionItem": {
                    "snippetSupport": true,
                    "resolveSupport": { "properties": ["documentation", "detail"] }
                }
            },
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "codeAction": { "resolveSupport": { "properties": ["edit"] } }
        },
        "workspace": {
            "symbol": { "resolveSupport": { "properties": ["location"] } },
            "didChangeWatchedFiles": { "dynamicRegistration": true }
        }
    });
    let params = InitializeParams {
        capabilities: serde_json::from_value(capabilities).expect("capabilities"),
        ..InitializeParams::default()
    };
    let support = ClientFeatureSupport::from_initialize(&params);
    assert!(support.completion_resolve_documentation);
    assert!(support.completion_resolve_detail);
    assert!(support.completion_snippets);
    assert!(support.hierarchical_document_symbols);
    assert!(support.workspace_symbol_resolve);
    assert!(support.code_action_resolve);
    assert!(support.watched_files_dynamic_registration);
}

#[test]
fn workspace_index_preserves_exports_and_callable_metadata() {
    let source = concat!(
        "export function build(input: string, mode: string = \"debug\") -> int { return 0; };\n",
        "private function secret() -> int { return 1; };\n",
        "export struct Config { name: string; };\n",
        "export enum Mode { Fast, Safe };\n",
    );
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let exports = index.exports_for_uri(&uri);
    assert!(exports.iter().any(|symbol| symbol.name == "build"));
    assert!(!exports.iter().any(|symbol| symbol.name == "secret"));
    let build = exports
        .iter()
        .find(|symbol| symbol.name == "build")
        .unwrap();
    let signature = build.signature.as_ref().unwrap();
    assert_eq!(signature.params[1].name, "mode");
    assert!(signature.params[1].has_default);
    assert_eq!(
        signature.params[1].default_repr.as_deref(),
        Some("\"debug\"")
    );
}

#[test]
fn workspace_index_models_structs_constructors_methods_and_callable_values() {
    let source = r#"
export struct User { name: string = "Obi"; age: int = 24; };
impl User {
    function label(self, prefix: string) -> string { return prefix + self.name; };
    function create(name: string) -> User { return User(name: name); };
    private function secret(mut self) -> string { return self.name; };
};
export var transform: fn(value: int) -> int = |value: int| value + 1;
"#;
    let uri = Url::parse("file:///workspace/models.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let symbols = index.symbols_for_uri(&uri);

    let user = symbols
        .iter()
        .find(|symbol| symbol.name == "User" && symbol.kind == IndexedSymbolKind::Struct)
        .expect("canonical struct should have its own indexed kind");
    assert!(user.exported);
    assert_eq!(user.detail.as_deref(), Some("struct"));

    let constructor = symbols
        .iter()
        .find(|symbol| symbol.kind == IndexedSymbolKind::Constructor && symbol.name == "User")
        .expect("struct constructor should be indexed separately");
    assert_eq!(constructor.container_name.as_deref(), Some("User"));
    let constructor_signature = constructor
        .signature
        .as_ref()
        .expect("constructor signature");
    assert_eq!(constructor_signature.return_type, "User");
    assert_eq!(
        constructor_signature
            .params
            .iter()
            .map(|param| (param.name.as_str(), param.ty.as_str(), param.has_default))
            .collect::<Vec<_>>(),
        vec![("name", "string", true), ("age", "int", true)]
    );

    let label = symbols
        .iter()
        .find(|symbol| symbol.semantic_path == "User::label")
        .expect("instance method should be indexed");
    assert_eq!(label.kind, IndexedSymbolKind::Method);
    assert_eq!(label.method_receiver, Some(IndexedMethodReceiver::Shared));
    assert_eq!(label.signature.as_ref().unwrap().params[0].name, "prefix");

    let create = symbols
        .iter()
        .find(|symbol| symbol.semantic_path == "User::create")
        .expect("static impl function should be indexed as a method");
    assert_eq!(create.method_receiver, Some(IndexedMethodReceiver::Static));

    let secret = symbols
        .iter()
        .find(|symbol| symbol.semantic_path == "User::secret")
        .expect("private methods remain indexed inside their owning document");
    assert!(secret.private);
    assert_eq!(secret.method_receiver, Some(IndexedMethodReceiver::Mutable));

    let transform = symbols
        .iter()
        .find(|symbol| symbol.name == "transform")
        .expect("callable variable should be indexed");
    assert_eq!(transform.kind, IndexedSymbolKind::Callable);
    let transform_signature = transform.signature.as_ref().expect("callable signature");
    assert_eq!(transform_signature.params[0].name, "value");
    assert_eq!(transform_signature.params[0].ty, "int");
    assert_eq!(transform_signature.return_type, "int");

    let exports = index.exports_for_uri(&uri);
    assert!(exports
        .iter()
        .any(|symbol| symbol.kind == IndexedSymbolKind::Struct && symbol.name == "User"));
    assert!(!exports
        .iter()
        .any(|symbol| symbol.kind == IndexedSymbolKind::Constructor && symbol.name == "User"));
    assert!(exports
        .iter()
        .any(|symbol| symbol.kind == IndexedSymbolKind::Callable && symbol.name == "transform"));
    assert!(!exports
        .iter()
        .any(|symbol| symbol.kind == IndexedSymbolKind::Method));

    assert_eq!(
        index
            .constructor_for_owner(&uri, "User")
            .and_then(|symbol| symbol.signature.as_ref())
            .map(|signature| signature.return_type.as_str()),
        Some("User")
    );
    assert_eq!(
        index
            .methods_for_owner(&uri, "User")
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect::<Vec<_>>(),
        vec!["create", "label", "secret"]
    );
}

fn context_from_marked(source: &str) -> EditorContext {
    let offset = source.find('|').expect("cursor marker");
    let clean = source.replacen('|', "", 1);
    editor_context(&clean, None, offset)
}

#[test]
fn task25_instance_member_completion_merges_fields_and_methods() {
    let declarations = r#"
struct User { name: string = "Obi"; age: int = 24; };
impl User {
    function label(self, prefix: string) -> string { return prefix + self.name; };
    function create(name: string) -> User { return User(name: name); };
};
"#;
    let analyzed = format!(
        "{declarations}\nfunction demo() -> void {{ var user: User = User(); user.name; }};"
    );
    let source =
        format!("{declarations}\nfunction demo() -> void {{ var user: User = User(); user.");
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(&analyzed, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let offset = source.rfind("user.").unwrap() + "user.".len();
    let items = typed_member_items_indexed(
        &source,
        offset,
        state.effective_symbols().expect("symbols"),
        &index,
        &uri,
    )
    .expect("member access");
    assert!(items
        .iter()
        .any(|item| item.label == "name" && item.kind == Some(CompletionItemKind::FIELD)));
    assert!(items
        .iter()
        .any(|item| item.label == "label" && item.kind == Some(CompletionItemKind::METHOD)));
    assert!(
        !items.iter().any(|item| item.label == "create"),
        "static methods do not belong on instances"
    );
}

#[test]
fn task25_static_member_completion_uses_impl_index() {
    let declarations = r#"
struct User { name: string = "Obi"; };
impl User {
    function label(self) -> string { return self.name; };
    function create(name: string) -> User { return User(name: name); };
};
"#;
    let source = format!("{declarations}\nfunction demo() -> void {{ User.");
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(declarations, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let offset = source.rfind("User.").unwrap() + "User.".len();
    let items = typed_member_items_indexed(
        &source,
        offset,
        state.effective_symbols().expect("symbols"),
        &index,
        &uri,
    )
    .expect("static member access");
    assert!(items
        .iter()
        .any(|item| item.label == "create" && item.kind == Some(CompletionItemKind::METHOD)));
    assert!(
        !items.iter().any(|item| item.label == "label"),
        "instance methods do not belong on the struct value"
    );
}

#[test]
fn task25_constructor_and_method_signature_help_use_workspace_index() {
    let declarations = r#"
struct User { name: string = "Obi"; age: int = 24; };
impl User { function label(self, prefix: string, suffix: string) -> string { return prefix + self.name + suffix; }; };
"#;
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(declarations, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let constructors = constructor_completion_items(
        state.effective_symbols().expect("symbols"),
        &index,
        &uri,
        &state,
        true,
    );
    let user_constructor = constructors
        .iter()
        .find(|item| item.label == "User")
        .expect("User constructor completion");
    assert_eq!(user_constructor.kind, Some(CompletionItemKind::CONSTRUCTOR));
    assert!(user_constructor
        .detail
        .as_deref()
        .is_some_and(|detail| detail.contains("User(")));

    let constructor_call = format!("{declarations}\nvar user: User = User(name: \"Ada\", ");
    let help = signature_help_at(
        &state,
        &index,
        &uri,
        &constructor_call,
        constructor_call.len(),
    )
    .expect("constructor signature help");
    assert!(help.signatures[0].label.contains("User(name: string ="));
    assert_eq!(help.active_parameter, Some(1));

    let method_call = format!(
        "{declarations}\nfunction demo() -> void {{ var user: User = User(); user.label(\"Ms \", "
    );
    let help = signature_help_at(&state, &index, &uri, &method_call, method_call.len())
        .expect("method signature help");
    assert!(help.signatures[0]
        .label
        .contains("label(prefix: string, suffix: string)"));
    assert_eq!(help.active_parameter, Some(1));
}

#[test]
fn task25_call_context_keeps_dotted_method_callee() {
    let ctx = context_from_marked("user.label(|)");
    let EditorContext::CallArguments { callee, .. } = ctx else {
        panic!("expected call context");
    };
    assert_eq!(callee, "user.label");
}

#[test]
fn task25_callable_values_get_named_signature_help_and_named_completion() {
    let source = r#"export var transform: fn(value: int) -> int = |value: int| value + 1;"#;
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let call = format!("{source}\ntransform(");
    let help = signature_help_at(&state, &index, &uri, &call, call.len())
        .expect("callable signature help");
    assert!(help.signatures[0]
        .label
        .contains("transform(value: int) -> int"));
    let items = named_argument_completion_items(&state, &index, &uri, &call, call.len())
        .expect("named argument completion");
    assert!(items.iter().any(|item| item.label == "value:"), "{items:?}");
}

#[test]
fn editor_context_recovers_selective_imports_and_paths() {
    assert!(matches!(
        context_from_marked("use pkg std::fs::{rea| };"),
        EditorContext::SelectiveImport {
            type_only: false,
            ..
        }
    ));
    assert!(matches!(
        context_from_marked("use mod types::{Con| };"),
        EditorContext::SelectiveImport {
            type_only: false,
            ..
        }
    ));
    assert!(matches!(
        context_from_marked("use pkg std::f|;"),
        EditorContext::ImportPath { package: true, .. }
    ));
    assert!(matches!(
        context_from_marked("// use mod x::{| }"),
        EditorContext::Suppressed
    ));
}

#[test]
fn editor_context_recovers_incomplete_call_arguments() {
    let context = context_from_marked("vidShrink(input: file, |");
    let EditorContext::CallArguments {
        callee,
        supplied,
        active_parameter,
        ..
    } = context
    else {
        panic!("expected call context");
    };
    assert_eq!(callee, "vidShrink");
    assert_eq!(supplied, vec!["input"]);
    assert_eq!(active_parameter, 1);
}

#[test]
fn import_completion_filters_type_only_private_and_duplicates() {
    let temp = tempfile::tempdir().unwrap();
    let module = temp.path().join("types.spar");
    std::fs::write(
        &module,
        concat!(
            "export struct Config { name: string; };\n",
            "export enum Mode { Fast, Safe };\n",
            "function build(input: string) -> int { return 0; };\n",
            "private function secret() -> int { return 0; };\n",
        ),
    )
    .unwrap();
    let mut already = HashSet::new();
    already.insert("Mode".to_string());
    let items = selective_import_completion_items(temp.path(), "types.spar", false, true, &already)
        .unwrap();
    let labels = items.into_iter().map(|item| item.label).collect::<Vec<_>>();
    assert!(labels.contains(&"Config".to_string()));
    assert!(!labels.contains(&"Mode".to_string()));
    assert!(!labels.contains(&"build".to_string()));
    assert!(!labels.contains(&"secret".to_string()));
}

#[test]
fn selective_import_completion_exposes_only_target_owned_exports() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("dep.spar"),
        "export function helper() -> int { return 1; };\n",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("api.spar"),
        concat!(
            "use mod dep::{ helper };\n",
            "export function build() -> int { return helper(); };\n",
        ),
    )
    .unwrap();

    let items =
        selective_import_completion_items(temp.path(), "api.spar", false, false, &HashSet::new())
            .unwrap();
    let labels = items.into_iter().map(|item| item.label).collect::<Vec<_>>();
    assert!(labels.contains(&"build".to_string()));
    assert!(
        !labels.contains(&"helper".to_string()),
        "transitively imported symbols must not be re-exported by completion"
    );
}

#[test]
fn package_selective_import_completion_uses_lockfile_exports() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let package = temp.path().join("toolkit");
    std::fs::create_dir_all(package.join("src")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join(spar::package::PACKAGE_MANIFEST_FILE),
        "// fixture\n",
    )
    .unwrap();
    std::fs::write(
        package.join("src/lib.spar"),
        concat!(
            "export function readText(path: string) -> string { return path; };\n",
            "private function secret() -> int { return 0; };\n",
            "export struct Options { encoding: string; };\n",
        ),
    )
    .unwrap();

    let package_id = "path-toolkit".to_string();
    let mut lockfile = spar::package::Lockfile::default();
    lockfile
        .root
        .insert("toolkit".to_string(), package_id.clone());
    lockfile.packages.insert(
        package_id,
        spar::package::LockedPackage {
            name: "toolkit".to_string(),
            version: "1.0.0".to_string(),
            source: spar::package::LockedSource::Path {
                path: package.to_string_lossy().into_owned(),
            },
            integrity: None,
            entry: "src/lib.spar".to_string(),
            dependencies: std::collections::BTreeMap::new(),
        },
    );
    lockfile
        .write_atomically(&project.join(spar::package::PACKAGE_LOCK_FILE))
        .unwrap();

    let values =
        selective_import_completion_items(&project, "toolkit", true, false, &HashSet::new())
            .unwrap();
    let labels = values
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert!(labels.contains(&"readText".to_string()));
    assert!(labels.contains(&"Options".to_string()));
    assert!(!labels.contains(&"secret".to_string()));
}

#[test]
fn import_path_completion_lists_only_spar_modules() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("utils.spar"), "var x: int = 1;").unwrap();
    std::fs::write(temp.path().join("utility.txt"), "no").unwrap();
    let items = import_path_completion_items(temp.path(), "ut", false);
    let labels = items.into_iter().map(|item| item.label).collect::<Vec<_>>();
    assert!(labels.contains(&"utils".to_string()));
    assert!(!labels.iter().any(|label| label.ends_with(".txt")));
    assert!(import_path_completion_items(temp.path(), "../", false).is_empty());
}

#[test]
fn use_import_completion_offers_exported_symbols_with_qualified_insert_text() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("utils.spar"),
        "export function sortFiles() -> int { return 1; }; private function secret() -> int { return 0; };",
    ).unwrap();
    let items = import_path_completion_items(temp.path(), "utils::so", false);
    let sort = items.iter().find(|item| item.label == "sortFiles").unwrap();
    assert_eq!(sort.insert_text.as_deref(), Some("utils::sortFiles"));
    assert!(!items.iter().any(|item| item.label == "secret"));
}

#[test]
fn signature_help_tracks_required_and_default_parameters() {
    let declaration =
        "function vidShrink(input: string, output: string, targetMb: float = 9.3) -> __shell { return __shell {}; };\n";
    let source = "vidShrink(input: \"in\", ";
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(declaration, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let help =
        signature_help_at(&state, &index, &uri, source, source.len()).expect("signature help");
    assert!(help.signatures[0].label.contains("targetMb: float = 9.3"));
    assert_eq!(help.active_parameter, Some(1));
}

#[test]
fn overload_navigation_and_signature_use_selected_declaration() {
    let source = concat!(
        "fn choose(value: int) -> int { return value; };\n",
        "fn choose(value: string) -> string { return value; };\n",
        "var selected: string = choose(value: \"x\");\n",
    );
    let uri = Url::parse("file:///workspace/overloads.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    assert_eq!(
        index
            .symbols_for_uri(&uri)
            .iter()
            .filter(|item| item.name == "choose")
            .count(),
        2
    );
    let call_start = source.rfind("choose").unwrap();
    let location = definition_at(
        &uri,
        &state,
        byte_offset_to_lsp_position(source, call_start + 2),
    )
    .expect("selected overload definition");
    assert_eq!(location.range.start.line, 1);
    let declaration = source.match_indices("choose").nth(1).unwrap().0;
    let own_location = definition_at(
        &uri,
        &state,
        byte_offset_to_lsp_position(source, declaration + 2),
    )
    .expect("overload declaration definition");
    assert_eq!(own_location.range.start.line, 1);
    let offset = source.rfind("\"x\"").unwrap() + 3;
    let help = signature_help_at(&state, &index, &uri, source, offset)
        .expect("selected overload signature");
    assert_eq!(help.signatures.len(), 1);
    assert!(
        help.signatures[0].label.contains("value: string"),
        "{help:#?}"
    );
}

#[test]
fn incomplete_overload_call_shows_candidates_without_choosing_one() {
    let declarations = concat!(
        "fn choose(value: int) -> int { return value; };\n",
        "fn choose(value: string) -> string { return value; };\n",
    );
    let uri = Url::parse("file:///workspace/overload_help.spar").unwrap();
    let state = SparLanguageServer::analyze(declarations, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let source = "choose(";
    let help = signature_help_at(&state, &index, &uri, source, source.len()).unwrap();
    assert_eq!(help.signatures.len(), 2);
    assert_eq!(help.active_signature, None);
    let items =
        named_argument_completion_items(&state, &index, &uri, source, source.len()).unwrap();
    let value = items.iter().find(|item| item.label == "value:").unwrap();
    assert_eq!(value.detail, None);
}

#[test]
fn pipe_completion_uses_the_only_compatible_overload() {
    let marked = concat!(
        "fn take(value: int, count: int) -> int { return value + count; };\n",
        "fn take(value: string, suffix: string) -> string { return value + suffix; };\n",
        "var text: string = \"x\";\n",
        "var result: string = text | <CURSOR>take(suffix: \"y\");\n",
    );
    let offset = marked.find("<CURSOR>").unwrap();
    let source = marked.replace("<CURSOR>", "");
    let state = SparLanguageServer::analyze(&source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let items = structured_pipe_completion_items(
        &source,
        offset,
        state.effective_symbols().unwrap(),
        true,
        None,
    )
    .expect("pipe completion");
    let take = items
        .iter()
        .find(|item| item.label == "take")
        .expect("take candidate");
    assert_eq!(take.insert_text.as_deref(), Some("take(${1:suffix})"));
}

#[test]
fn imported_overload_definition_uses_selected_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let imported = dir.path().join("base.spar");
    std::fs::write(
        &imported,
        concat!(
            "export fn choose(value: int) -> int { return value; };\n",
            "export fn choose(value: string) -> string { return value; };\n",
        ),
    )
    .unwrap();
    let source = "use mod base;\nvar selected: string = base::choose(value: \"x\");\n";
    let uri = Url::from_file_path(dir.path().join("main.spar")).unwrap();
    let state = SparLanguageServer::analyze(source, dir.path());
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let offset = source.rfind("choose").unwrap() + 2;
    let location = definition_at(&uri, &state, byte_offset_to_lsp_position(source, offset))
        .expect("selected imported definition");
    assert_eq!(location.uri, Url::from_file_path(&imported).unwrap());
    assert_eq!(location.range.start.line, 1);
    let mut index = WorkspaceIndex::default();
    let imported_uri = Url::from_file_path(&imported).unwrap();
    index.replace_document(
        &imported_uri,
        &SparLanguageServer::analyze(&std::fs::read_to_string(&imported).unwrap(), dir.path()),
    );
    let signature_offset = source.rfind("\"x\"").unwrap() + 3;
    let help = signature_help_at(&state, &index, &uri, source, signature_offset)
        .expect("selected imported signature");
    assert_eq!(help.signatures.len(), 1);
    assert!(
        help.signatures[0].label.contains("value: string"),
        "{help:#?}"
    );
}

#[tokio::test]
async fn selectively_imported_overload_definition_uses_selected_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let imported = dir.path().join("base.spar");
    std::fs::write(
        &imported,
        concat!(
            "export fn choose(value: int) -> int { return value; };\n",
            "export fn choose(value: string) -> string { return value; };\n",
        ),
    )
    .unwrap();
    let source = "use mod base::{choose};\nvar selected: string = choose(value: \"x\");\n";
    let main_path = dir.path().join("main.spar");
    std::fs::write(&main_path, source).unwrap();
    let uri = Url::from_file_path(&main_path).unwrap();
    let state = SparLanguageServer::analyze_path(source, &main_path);
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let offset = source.rfind("choose").unwrap() + 2;
    let location = definition_at(&uri, &state, byte_offset_to_lsp_position(source, offset));
    assert!(
        location.is_some(),
        "selection={:?}; import symbols={:?}",
        selected_overload_span(&state, offset),
        state.spliced_import_symbols.keys().collect::<Vec<_>>()
    );
    let location = location.unwrap();
    assert_eq!(location.uri, Url::from_file_path(&imported).unwrap());
    assert_eq!(location.range.start.line, 1);
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    server
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "spar".into(),
                version: 1,
                text: source.into(),
            },
        })
        .await;
    let response = server
        .goto_definition(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: byte_offset_to_lsp_position(source, offset),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap();
    assert!(
        matches!(response, Some(GotoDefinitionResponse::Scalar(location)) if location.uri == Url::from_file_path(&imported).unwrap() && location.range.start.line == 1)
    );
}

#[test]
fn overload_references_only_include_the_selected_signature() {
    let source = concat!(
        "fn choose(value: int) -> int { return value; };\n",
        "fn choose(value: string) -> string { return value; };\n",
        "var number: int = choose(value: 1);\n",
        "var text: string = choose(value: \"x\");\n",
    );
    let uri = Url::parse("file:///workspace/overload_references.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let call = source.rfind("choose").unwrap();
    let definition =
        definition_at(&uri, &state, byte_offset_to_lsp_position(source, call)).unwrap();
    let refs = compute_references(
        "choose",
        definition,
        source.to_string(),
        &HashMap::new(),
        false,
    );
    assert_eq!(refs.len(), 1, "{refs:#?}");
    assert_eq!(refs[0].range.start.line, 3);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let target = semantic_target_at(
        &uri,
        &state,
        byte_offset_to_lsp_position(source, call),
        &index,
    )
    .unwrap();
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    let lines = occurrences
        .iter()
        .map(|item| item.range.start.line)
        .collect::<Vec<_>>();
    assert_eq!(lines, vec![1, 3], "{occurrences:#?}");
}

#[test]
fn ambiguous_pipe_completion_inserts_only_the_name() {
    let marked = concat!(
        "fn take(value: int, count: int) -> int { return value + count; };\n",
        "fn take(value: int, label: string) -> int { return value; };\n",
        "var result: int = 1 | <CURSOR>take(count: 2);\n",
    );
    let offset = marked.find("<CURSOR>").unwrap();
    let source = marked.replace("<CURSOR>", "");
    let state = SparLanguageServer::analyze(&source, std::path::Path::new("/workspace"));
    let items = structured_pipe_completion_items(
        &source,
        offset,
        state.effective_symbols().unwrap(),
        true,
        None,
    )
    .unwrap();
    let take = items.iter().find(|item| item.label == "take").unwrap();
    assert_eq!(take.insert_text.as_deref(), Some("take"));
    assert_eq!(take.insert_text_format, Some(InsertTextFormat::PLAIN_TEXT));
}

#[test]
fn named_argument_completion_omits_supplied_and_sorts_required_first() {
    let valid =
        "function deploy(input: string, output: string, mode: string = \"debug\") -> int { return 0; };\n";
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(valid, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let source = "deploy(input: \"x\", ";
    let items =
        named_argument_completion_items(&state, &index, &uri, source, source.len()).unwrap();
    assert_eq!(items[0].label, "output:");
    assert!(items.iter().any(|item| item.label == "mode:"));
    assert!(!items.iter().any(|item| item.label == "input:"));
}

#[test]
fn document_symbol_response_has_hierarchy_and_flat_fallback() {
    let source = concat!(
        "export struct Config { name: string; };\n",
        "function build(input: string) -> int { return 0; };\n",
        "export enum Mode { Fast, Safe };\n",
    );
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let nested = document_symbol_response(&uri, &state, true);
    let DocumentSymbolResponse::Nested(symbols) = nested else {
        panic!("expected nested symbols");
    };
    assert!(symbols.iter().any(|symbol| symbol.name == "Config"
        && symbol
            .children
            .as_ref()
            .is_some_and(|children| children.iter().any(|child| child.name == "name"))));
    let flat = document_symbol_response(&uri, &state, false);
    let DocumentSymbolResponse::Flat(symbols) = flat else {
        panic!("expected flat symbols");
    };
    assert!(symbols
        .iter()
        .any(|symbol| symbol.name == "input" && symbol.container_name.as_deref() == Some("build")));
}

#[test]
fn workspace_symbol_query_is_cached_deterministic_and_private_filtered() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source = concat!(
        "export function buildApp() -> int { return 0; };\n",
        "private function buildSecret() -> int { return 0; };\n",
    );
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let symbols = workspace_symbols(&index, "build");
    assert!(symbols.iter().any(|symbol| symbol.name == "buildApp"));
    assert!(!symbols.iter().any(|symbol| symbol.name == "buildSecret"));
}

#[test]
fn document_highlight_respects_local_shadowing() {
    let source = concat!(
        "export var value: int = 1;\n",
        "function first(value: int) -> int { return value; };\n",
        "function second() -> int { var value: int = 2; return value; };\n",
    );
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let call_offset = source.find("return value; };\nfunction second").unwrap() + "return ".len();
    let pos = byte_offset_to_lsp_position(source, call_offset);
    let target = semantic_target_at(&uri, &state, pos, &index).expect("semantic target");
    assert!(target.local_decl_byte.is_some());
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(
        occurrences.len(),
        2,
        "parameter declaration + its return use only"
    );
    assert!(occurrences
        .iter()
        .any(|occurrence| occurrence.role == SemanticOccurrenceRole::Declaration));
    assert!(occurrences
        .iter()
        .any(|occurrence| occurrence.role == SemanticOccurrenceRole::Read));
}

#[test]
fn document_highlight_tracks_selective_import_origin() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    std::fs::write(&lib, "export function build() -> int { return 1; };\n").unwrap();
    let source = "use mod lib::{ build };\nfunction run() -> int { return build(); };\n";
    std::fs::write(&main, source).unwrap();
    let state = SparLanguageServer::analyze_path(source, &main);
    let lib_source = std::fs::read_to_string(&lib).unwrap();
    let lib_state = SparLanguageServer::analyze_path(&lib_source, &lib);
    let uri = Url::from_file_path(&main).unwrap();
    let lib_uri = Url::from_file_path(&lib).unwrap();
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    index.replace_document(&lib_uri, &lib_state);
    let offset = source.rfind("build()").unwrap();
    let target = semantic_target_at(
        &uri,
        &state,
        byte_offset_to_lsp_position(source, offset),
        &index,
    )
    .unwrap();
    assert_eq!(target.declaration.uri, lib_uri);
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert!(
        occurrences.len() >= 2,
        "import item and call should share identity"
    );
}

#[test]
fn document_highlight_includes_native_shell_interpolation() {
    let source = concat!(
        "function show(input: string) -> __shell {\n",
        "    return __shell { echo \"${input}\"; };\n",
        "};\n",
    );
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let use_byte = source.rfind("input").unwrap();
    let target = semantic_target_at(
        &uri,
        &state,
        byte_offset_to_lsp_position(source, use_byte),
        &index,
    )
    .expect("semantic target");
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(
        occurrences.len(),
        2,
        "parameter declaration + shell interpolation use"
    );
}

#[test]
fn semantic_occurrences_follow_exported_symbol_across_files() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    let lib_source = "export function build() -> int { return 1; };\n";
    let main_source = "use mod lib::{ build };\nfunction run() -> int { return build(); };\n";
    std::fs::write(&lib, lib_source).unwrap();
    std::fs::write(&main, main_source).unwrap();
    let lib_uri = Url::from_file_path(&lib).unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();
    let lib_state = SparLanguageServer::analyze_path(lib_source, &lib);
    let main_state = SparLanguageServer::analyze_path(main_source, &main);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);
    index.replace_document(&main_uri, &main_state);

    let call_byte = main_source.rfind("build").unwrap();
    let target = semantic_target_at(
        &main_uri,
        &main_state,
        byte_offset_to_lsp_position(main_source, call_byte),
        &index,
    )
    .expect("target");
    assert_eq!(target.declaration.uri, lib_uri);
    let lib_occurrences = semantic_occurrences_in_document(&lib_uri, &lib_state, &target, &index);
    let main_occurrences =
        semantic_occurrences_in_document(&main_uri, &main_state, &target, &index);
    assert_eq!(lib_occurrences.len(), 1, "declaration");
    assert_eq!(main_occurrences.len(), 2, "selective import + call");
}

#[test]
fn prepare_rename_rejects_bundled_stdlib_declaration() {
    let path = spar::resolve_bundled_stdlib_import("std/fs").expect("std/fs");
    let uri = Url::from_file_path(&path).unwrap();
    let target = SemanticTarget {
        id: SymbolId("std-readText".to_string()),
        name: "readText".to_string(),
        declaration: Location::new(uri.clone(), Range::default()),
        definition_key: Location::new(uri, Range::default()),
        local_decl_byte: None,
        alias_scope: None,
    };
    assert!(!declaration_is_editable(
        &target,
        Some(std::path::Path::new("/workspace"))
    ));
}

#[test]
fn rename_name_validation_tracks_symbol_kind() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let symbol = IndexedSymbol {
        id: SymbolId("type".into()),
        name: "Config".into(),
        semantic_path: "Config".into(),
        kind: IndexedSymbolKind::Type,
        uri,
        range: Range::default(),
        selection_range: Range::default(),
        container_name: None,
        exported: true,
        private: false,
        signature: None,
        method_receiver: None,
        is_const: false,
        detail: None,
        documentation: None,
    };
    assert!(is_valid_rename(Some(&symbol), "ServerConfig"));
    assert!(!is_valid_rename(Some(&symbol), "serverConfig"));
}

#[test]
fn auto_import_candidate_and_new_import_edit_are_portable() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    let lib_source =
        "export function writeText(path: string, content: string) -> int { return 0; };\n";
    std::fs::write(&lib, lib_source).unwrap();
    std::fs::write(
        &main,
        "var result: int = writeText(path: \"x\", content: \"y\");\n",
    )
    .unwrap();
    let lib_uri = Url::from_file_path(&lib).unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();
    let lib_state = SparLanguageServer::analyze_path(lib_source, &lib);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);
    let candidates = auto_import_candidates(&index, "writeText", &main_uri, false);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].import_path, "lib");
    let edit = build_import_workspace_edit("var x: int = 1;\n", &main_uri, &candidates[0]);
    let mut changes = edit.changes.unwrap();
    let edits = changes.remove(&main_uri).unwrap();
    assert!(edits[0].new_text.contains("use mod lib::writeText;"));
}

#[test]
fn auto_import_candidate_uses_stdlib_package_path_instead_of_filesystem_path() {
    let temp = tempfile::tempdir().unwrap();
    let main = temp.path().join("main.spar");
    std::fs::write(&main, "var x: string = readText(\"a.txt\");\n").unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();

    let std_path = spar::resolve_bundled_stdlib_import("std/fs").expect("std/fs path");
    let std_source = std::fs::read_to_string(&std_path).unwrap();
    let std_uri = Url::from_file_path(&std_path).unwrap();
    let std_state = SparLanguageServer::analyze_path(&std_source, &std_path);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&std_uri, &std_state);

    let candidates = auto_import_candidates(&index, "readText", &main_uri, false);
    assert!(candidates.iter().any(|candidate| {
        candidate.import_path == "std/fs" && candidate.package && candidate.name == "readText"
    }));
}

#[test]
fn auto_import_candidate_maps_dependency_submodule_to_package_request() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let package = temp.path().join("toolkit");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(package.join("src")).unwrap();
    std::fs::write(
        project.join(spar::package::PACKAGE_MANIFEST_FILE),
        "// fixture\n",
    )
    .unwrap();
    std::fs::write(
        package.join("src/lib.spar"),
        "function root() -> int { return 0; };\n",
    )
    .unwrap();
    let module = package.join("src/io.spar");
    let module_source = "export function writeText(path: string) -> int { return 0; };\n";
    std::fs::write(&module, module_source).unwrap();
    let current = project.join("src/main.spar");
    std::fs::write(&current, "var x: int = writeText(path: \"x\");\n").unwrap();

    let package_id = "path-toolkit".to_string();
    let mut lockfile = spar::package::Lockfile::default();
    lockfile
        .root
        .insert("toolkit".to_string(), package_id.clone());
    lockfile.packages.insert(
        package_id,
        spar::package::LockedPackage {
            name: "toolkit".to_string(),
            version: "1.0.0".to_string(),
            source: spar::package::LockedSource::Path {
                path: package.to_string_lossy().into_owned(),
            },
            integrity: None,
            entry: "src/lib.spar".to_string(),
            dependencies: std::collections::BTreeMap::new(),
        },
    );
    lockfile
        .write_atomically(&project.join(spar::package::PACKAGE_LOCK_FILE))
        .unwrap();

    let module_uri = Url::from_file_path(&module).unwrap();
    let current_uri = Url::from_file_path(&current).unwrap();
    let module_state = SparLanguageServer::analyze_path(module_source, &module);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&module_uri, &module_state);

    let candidates = auto_import_candidates(&index, "writeText", &current_uri, false);
    assert!(candidates.iter().any(|candidate| {
        candidate.import_path == "toolkit/io" && candidate.package && candidate.name == "writeText"
    }));
}

#[test]
fn import_edit_merges_compatible_import_without_duplicate() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let candidate = AutoImportCandidate {
        symbol_id: SymbolId("x".into()),
        import_path: "lib".into(),
        package: false,
        type_only: false,
        name: "writeText".into(),
    };
    let source = "use mod lib::{ readText };\nvar x: int = 1;\n";
    let edit = build_import_workspace_edit(source, &uri, &candidate);
    let mut changes = edit.changes.unwrap();
    let edits = changes.remove(&uri).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, ", writeText");
}

#[test]
fn auto_import_code_action_requires_matching_unresolved_diagnostic() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    let lib_source =
        "export function writeText(path: string, content: string) -> int { return 0; };\n";
    let main_source = "var result: int = writeText(path: \"x\", content: \"y\");\n";
    std::fs::write(&lib, lib_source).unwrap();
    std::fs::write(&main, main_source).unwrap();

    let lib_uri = Url::from_file_path(&lib).unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();
    let lib_state = SparLanguageServer::analyze_path(lib_source, &lib);
    let main_state = SparLanguageServer::analyze_path(main_source, &main);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);

    let start_byte = main_source.find("writeText").unwrap();
    let start = byte_offset_to_lsp_position(main_source, start_byte);
    let end = byte_offset_to_lsp_position(main_source, start_byte + "writeText".len());
    let range = Range { start, end };

    assert!(code_actions_for_unresolved(&main_state, &index, &main_uri, range, &[]).is_empty());

    let diagnostic = Diagnostic {
        range,
        severity: Some(DiagnosticSeverity::ERROR),
        message: "undefined function `writeText`".to_string(),
        ..Diagnostic::default()
    };
    let actions = code_actions_for_unresolved(&main_state, &index, &main_uri, range, &[diagnostic]);
    assert_eq!(actions.len(), 1);
    let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
        panic!("expected direct CodeAction");
    };
    assert!(action.command.is_none());
    assert!(action.edit.is_some());
}

fn derive_implementation_action(source: &str, path: &std::path::Path) -> Option<CodeAction> {
    let uri = Url::from_file_path(path).ok()?;
    let mut state = SparLanguageServer::analyze_path(source, path);
    state.version = Some(17);
    let diagnostic = state.diagnostics().into_iter().find(|diagnostic| {
        diagnostic.message.starts_with("unknown derive `")
            || diagnostic.message.starts_with("cannot derive `")
    })?;
    missing_derive_impl_quick_fixes(&state, &uri, diagnostic.range, &[diagnostic])
        .into_iter()
        .find_map(|action| match action {
            CodeActionOrCommand::CodeAction(action) => Some(action),
            _ => None,
        })
}

fn apply_derive_implementation_action(source: &str, action: &CodeAction) -> String {
    let DocumentChanges::Edits(documents) = action
        .edit
        .as_ref()
        .unwrap()
        .document_changes
        .as_ref()
        .unwrap()
    else {
        panic!("expected versioned document edits")
    };
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0].text_document.version, Some(17));
    let mut edits = documents[0]
        .edits
        .iter()
        .map(|edit| match edit {
            OneOf::Left(edit) => edit,
            _ => panic!("expected text edit"),
        })
        .collect::<Vec<_>>();
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    let mut updated = source.to_string();
    for edit in edits {
        let start = lsp_pos_to_byte_offset(&updated, edit.range.start);
        let end = lsp_pos_to_byte_offset(&updated, edit.range.end);
        updated.replace_range(start..end, &edit.new_text);
    }
    updated
}

#[test]
fn missing_derive_quick_fix_preserves_other_derives_and_generates_all_required_methods() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("user.spar");
    let source = "trait Serializer { fn serialize(self) -> string; fn size(self, other: Self) -> int; };\n#[derive(Debug, Serializer)]\nstruct User { name: string; };\n";
    let action = derive_implementation_action(source, &path).expect("custom derive quick fix");
    assert_eq!(action.title, "Generate `impl Serializer for User`");
    let updated = apply_derive_implementation_action(source, &action);
    assert!(updated.contains("#[derive(Debug)]"), "{updated}");
    assert!(updated.contains("impl Serializer for User"), "{updated}");
    assert!(
        updated.contains("fn serialize(self) -> string"),
        "{updated}"
    );
    assert!(
        updated.contains("fn size(self, other: User) -> int"),
        "{updated}"
    );
    assert_eq!(updated.matches("TODO: implement Serializer.").count(), 2);
    let checked = SparLanguageServer::analyze_path(&updated, &path);
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);
}

#[tokio::test]
async fn required_trait_method_diagnostic_offers_valid_implementation_action() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("user.spar");
    let uri = Url::from_file_path(&path).unwrap();
    let source = "trait Serializer { fn serialize(self) -> string; };\n#[derive(Serializer)]\nstruct User { name: string; };\n";
    let mut state = SparLanguageServer::analyze_path(source, &path);
    state.version = Some(17);
    let diagnostic = state
        .diagnostics()
        .into_iter()
        .find(|diagnostic| diagnostic.message.starts_with("cannot derive `Serializer`"))
        .expect("required method diagnostic");
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::from([(uri.clone(), state)]))),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let actions = service
        .inner()
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri },
            range: diagnostic.range,
            context: CodeActionContext {
                diagnostics: vec![diagnostic],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await
        .unwrap()
        .expect("derive code actions");
    let action = actions
        .iter()
        .find_map(|candidate| match candidate {
            CodeActionOrCommand::CodeAction(action)
                if action.title == "Generate `impl Serializer for User`" =>
            {
                Some(action)
            }
            _ => None,
        })
        .expect("generate implementation action");
    let updated = apply_derive_implementation_action(source, action);
    assert!(!updated.contains("#[derive(Serializer)]"), "{updated}");
    assert!(updated.contains("impl Serializer for User"), "{updated}");
    assert!(
        updated.contains("fn serialize(self) -> string"),
        "{updated}"
    );
    assert!(
        updated.contains("panic(message: \"TODO: implement Serializer.serialize\")"),
        "{updated}"
    );
    let checked = SparLanguageServer::analyze_path(&updated, &path);
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);
}

#[test]
fn missing_derive_quick_fix_substitutes_generic_struct_types() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("generic.spar");
    let source = "trait Rebuild { fn rebuild(self) -> Self; fn pair(self, others: List<Self>) -> List<Self>; };\n#[derive(Rebuild)]\nstruct Box<T> { value: T; };\n";
    let action = derive_implementation_action(source, &path).expect("generic derive quick fix");
    let updated = apply_derive_implementation_action(source, &action);
    assert!(!updated.contains("#[derive(Rebuild)]"), "{updated}");
    assert!(updated.contains("impl<T> Rebuild for Box<T>"), "{updated}");
    assert!(updated.contains("fn rebuild(self) -> Box<T>"), "{updated}");
    assert!(
        updated.contains("others: List<Box<T>>) -> List<Box<T>>"),
        "{updated}"
    );
    let checked = SparLanguageServer::analyze_path(&updated, &path);
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);
}

#[test]
fn missing_derive_quick_fix_substitutes_fixed_list_self_and_preserves_crlf() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("user.spar");
    let source = "trait Rebuild { fn pair(self, others: FixedList<Self, 2>) -> FixedList<Self, 2>; };\r\n#[derive(Rebuild)]\r\nstruct User {};\r\n";
    let action = derive_implementation_action(source, &path).expect("fixed list derive quick fix");
    let updated = apply_derive_implementation_action(source, &action);
    assert!(
        updated.contains("others: FixedList<User, 2>) -> FixedList<User, 2>"),
        "{updated}"
    );
    assert!(!updated.replace("\r\n", "").contains('\n'), "{updated:?}");
    let checked = SparLanguageServer::analyze_path(&updated, &path);
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);
}

#[test]
fn missing_derive_quick_fix_uses_imported_trait_and_avoids_conflicting_impl() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("contracts.spar"),
        "export trait Serializer { fn serialize(self) -> string; };",
    )
    .unwrap();
    let path = root.path().join("user.spar");
    let source =
        "use mod contracts::Serializer;\n#[derive(Serializer)]\nstruct User { name: string; };\n";
    let action = derive_implementation_action(source, &path).expect("imported trait quick fix");
    let updated = apply_derive_implementation_action(source, &action);
    assert!(updated.contains("impl Serializer for User"), "{updated}");
    let checked = SparLanguageServer::analyze_path(&updated, &path);
    assert!(checked.errors.is_empty(), "{:#?}", checked.errors);

    let conflict = format!("{source}impl Serializer for User {{ fn serialize(self) -> string {{ return self.name; }}; }};\n");
    assert!(derive_implementation_action(&conflict, &path).is_none());
}

#[test]
fn semantic_token_legend_keeps_existing_indices_and_appends_shell_types() {
    assert_eq!(TOKEN_TYPES[0], SemanticTokenType::VARIABLE);
    assert_eq!(TOKEN_TYPES[1], SemanticTokenType::FUNCTION);
    assert_eq!(TOKEN_TYPES[11], SemanticTokenType::new("functionGroup"));
    assert_eq!(TOKEN_TYPES[12], SemanticTokenType::new("shellCommand"));
    assert_eq!(TOKEN_TYPES[13], SemanticTokenType::new("shellBuiltin"));
    assert_eq!(TOKEN_TYPES[14], SemanticTokenType::new("shellArgument"));
    assert_eq!(TOKEN_TYPES[15], SemanticTokenType::new("shellFlag"));
    assert_eq!(
        TOKEN_TYPES[19],
        SemanticTokenType::new("shellInterpolation")
    );
}

#[test]
fn command_resolution_is_non_executing_and_path_aware() {
    let temp = tempfile::tempdir().unwrap();
    let tool = temp.path().join("fake-tool");
    std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&tool).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&tool, permissions).unwrap();
    }
    let path = std::env::join_paths([temp.path()]).unwrap();
    let resolver = CommandResolver::with_path(Some(path.as_os_str()));
    assert_eq!(resolver.resolve("cd"), CommandResolution::Builtin);
    assert_eq!(resolver.resolve("fake-tool"), CommandResolution::Resolved);
    assert_eq!(
        resolver.resolve("missing-tool"),
        CommandResolution::Unresolved
    );
}

#[test]
fn shell_semantic_tokens_classify_command_flags_and_interpolation() {
    let source =
        "function demo(input: string) -> __shell { return __shell { echo -n \"${input}\"; }; };\n";
    let program = raw_program_for_source(source).expect("program");
    let mut raw = Vec::new();
    collect_tokens_from_program(&program, source, &mut raw);
    assert!(raw.iter().any(|token| token.token_type == TT_SHELL_BUILTIN));
    assert!(raw.iter().any(|token| token.token_type == TT_SHELL_FLAG));
    assert!(raw
        .iter()
        .any(|token| token.token_type == TT_SHELL_INTERPOLATION));
}

#[test]
fn signature_help_resolves_cross_file_function_group_member() {
    let temp = tempfile::tempdir().unwrap();
    let shared = temp.path().join("shared.spar");
    let main = temp.path().join("main.spar");
    std::fs::write(
        &shared,
        "functionGroup Tools { function run(input: string, mode: string = \"fast\") -> int { return 0; } };\n",
    )
    .unwrap();
    let source = "use mod shared as shared;\nvar result: int = shared::Tools::run(input: \"x\", mode: \"fast\");\n";
    std::fs::write(&main, source).unwrap();
    let state = SparLanguageServer::analyze_path(source, &main);
    let index = WorkspaceIndex::default();
    let call = "shared::Tools::run(input: \"x\", ";
    let uri = Url::from_file_path(&main).unwrap();
    let help = signature_help_at(&state, &index, &uri, call, call.len()).expect("signature help");
    assert!(help.signatures[0]
        .label
        .contains("run(input: string, mode: string ="));
    assert_eq!(help.active_parameter, Some(1));
}

#[test]
fn foreign_shell_does_not_emit_native_shell_semantic_classes() {
    let source = r#"function main() -> __shell {
    return __shell bash {
        printf "%s" "$HOME"
    };
};
"#;
    let program = raw_program_for_source(source).expect("program");
    let mut raw = Vec::new();
    collect_tokens_from_program(&program, source, &mut raw);
    assert!(
        !raw.iter()
            .any(|token| (TT_SHELL_COMMAND..=TT_SHELL_INTERPOLATION).contains(&token.token_type)),
        "foreign-shell contents must be left to the editor's embedded grammar"
    );
}

#[test]
fn advertised_capabilities_cover_portable_intelligence_core() {
    let capabilities = advertised_server_capabilities();
    assert!(capabilities.completion_provider.is_some());
    assert!(capabilities.hover_provider.is_some());
    assert!(capabilities.definition_provider.is_some());
    assert!(capabilities.references_provider.is_some());
    assert!(capabilities.document_formatting_provider.is_some());
    assert!(capabilities.semantic_tokens_provider.is_some());
    assert!(capabilities.signature_help_provider.is_some());
    assert!(capabilities.document_highlight_provider.is_some());
    assert!(capabilities.document_symbol_provider.is_some());
    assert!(capabilities.workspace_symbol_provider.is_some());
    assert!(capabilities.rename_provider.is_some());
    assert!(capabilities.code_action_provider.is_some());
    assert_eq!(
        capabilities
            .completion_provider
            .as_ref()
            .and_then(|options| options.resolve_provider),
        Some(true)
    );
}

#[test]
fn minimal_client_completion_is_plain_and_rich_client_gets_required_arg_snippet() {
    let source =
        "function deploy(input: string, output: string, mode: string = \"debug\") -> int { return 0; };\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols");

    let plain = function_completion_items(&symbols.functions, false);
    let plain_deploy = plain
        .iter()
        .find(|item| item.label == "deploy")
        .expect("deploy");
    assert_eq!(plain_deploy.insert_text.as_deref(), Some("deploy"));
    assert_eq!(
        plain_deploy.insert_text_format,
        Some(InsertTextFormat::PLAIN_TEXT)
    );

    let snippets = function_completion_items(&symbols.functions, true);
    let snippet = snippets
        .iter()
        .find(|item| item.label == "deploy")
        .expect("deploy");
    assert_eq!(snippet.insert_text_format, Some(InsertTextFormat::SNIPPET));
    let inserted = snippet.insert_text.as_deref().expect("snippet text");
    assert!(inserted.contains("input: ${1}"));
    assert!(inserted.contains("output: ${2}"));
    assert!(
        !inserted.contains("mode:"),
        "defaulted args stay opt-in through Ctrl+Space"
    );
}

#[test]
fn lsp_positions_use_utf16_not_utf8_bytes() {
    let source = "var emoji: string = \"😀\"; value";
    let value_byte = source.find("value").unwrap();
    let position = byte_offset_to_lsp_position(source, value_byte);
    assert_eq!(lsp_pos_to_byte_offset(source, position), value_byte);
    assert_eq!(word_at_position(source, position), "value");
}

#[test]
fn portable_payloads_have_no_editor_specific_commands_or_uris() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let candidate = AutoImportCandidate {
        symbol_id: SymbolId("candidate".into()),
        import_path: "std/fs".into(),
        package: true,
        type_only: false,
        name: "readText".into(),
    };
    let edit = build_import_workspace_edit("var x: int = 1;\n", &uri, &candidate);
    let action = CodeActionOrCommand::CodeAction(CodeAction {
        title: "Import `readText` from `std/fs`".into(),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: None,
        edit: Some(edit),
        command: None,
        is_preferred: Some(true),
        disabled: None,
        data: None,
    });
    let serialized = serde_json::to_string(&action).unwrap();
    assert!(!serialized.to_ascii_lowercase().contains("vscode"));
    assert!(
        !serialized.contains("command"),
        "core auto-import uses direct WorkspaceEdit"
    );
    assert!(serialized.contains("file:///workspace/main.spar"));
}

#[test]
fn completion_resolve_respects_negotiated_properties() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source = "function build(input: string) -> int { return 0; };\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let symbol = index.find_by_name("build").into_iter().next().unwrap();
    let item = CompletionItem {
        label: "build".into(),
        data: Some(serde_json::json!({ "symbolId": symbol.id.0 })),
        ..Default::default()
    };
    let minimal = enrich_completion_from_index(item.clone(), &index, false, false);
    assert!(minimal.detail.is_none());
    assert!(minimal.documentation.is_none());
    let rich = enrich_completion_from_index(item, &index, true, true);
    assert!(rich.detail.is_some());
    assert!(rich.documentation.is_some());
}

fn utf16_column_to_byte(line: &str, column: u32) -> usize {
    let target = column as usize;
    let mut units = 0usize;
    for (byte, character) in line.char_indices() {
        if units >= target {
            return byte;
        }
        units += character.len_utf16();
    }
    line.len()
}

fn rendered_tokens(source: &str) -> Vec<(String, u32, u32)> {
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    let lines: Vec<&str> = source.split('\n').collect();
    build_semantic_raw_tokens(&state)
        .iter()
        .map(|token| {
            let line = lines[token.line as usize];
            let start = utf16_column_to_byte(line, token.start_char);
            let end = utf16_column_to_byte(line, token.start_char + token.length);
            let text = line[start..end].to_string();
            (text, token.token_type, token.modifiers)
        })
        .collect()
}

const TOKEN_FIXTURE: &str = concat!(
    "use pkg std::fs::{ writeText, readText };\n",
    "function f(a: int) -> int { return a; };\n",
    "var s: string = readText(path: \"x\");\n",
    "writeText(path: \"a\", content: s);\n",
    "var msg: string = \"error and var inside string\";\n",
    "// comment with function and int\n",
);

#[test]
fn semantic_tokens_are_in_bounds_sorted_and_non_overlapping() {
    let state = SparLanguageServer::analyze(TOKEN_FIXTURE, std::path::Path::new("."));
    let tokens = build_semantic_raw_tokens(&state);
    assert!(!tokens.is_empty());
    let lines: Vec<&str> = TOKEN_FIXTURE.split('\n').collect();
    let mut previous: Option<&RawToken> = None;
    for token in &tokens {
        let line = lines.get(token.line as usize).expect("token line in range");
        assert!(token.length > 0);
        assert!((token.start_char + token.length) as usize <= line.chars().count());
        if let Some(prev) = previous {
            assert!(
                (token.line, token.start_char) > (prev.line, prev.start_char),
                "not strictly sorted: {prev:?} then {token:?}"
            );
            if prev.line == token.line {
                assert!(
                    token.start_char >= prev.start_char + prev.length,
                    "overlap: {prev:?} {token:?}"
                );
            }
        }
        previous = Some(token);
    }
}

#[test]
fn semantic_tokens_text_is_identifier_like_for_non_shell_types() {
    for (text, token_type, _) in rendered_tokens(TOKEN_FIXTURE) {
        let shell = matches!(
            token_type,
            TT_SHELL_COMMAND
                | TT_SHELL_BUILTIN
                | TT_SHELL_ARGUMENT
                | TT_SHELL_FLAG
                | TT_SHELL_OPERATOR
                | TT_SHELL_REDIRECT
                | TT_SHELL_ENVIRONMENT
                | TT_SHELL_INTERPOLATION
        );
        if !shell {
            assert!(
                text.chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-'),
                "non-identifier token text {text:?}"
            );
        }
    }
}

#[test]
fn imported_names_produce_a_single_token_on_the_import_line() {
    let tokens = rendered_tokens(TOKEN_FIXTURE);
    let write_text = tokens
        .iter()
        .filter(|(text, _, _)| text == "writeText")
        .count();
    // one on the import line, one at the call site on line 4
    assert_eq!(write_text, 2);
}

#[test]
fn broken_syntax_still_yields_keyword_tokens() {
    // Missing `;` after the first statement: no AST, but keywords must still color.
    let source = "var a: int = 1\nvar b: string = \"x\";\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    assert!(state.ast.is_none(), "fixture must fail to parse");
    let tokens = rendered_tokens(source);
    assert!(tokens
        .iter()
        .any(|(text, ty, _)| text == "var" && *ty == TT_DECLARATION_KEYWORD));
    assert!(tokens
        .iter()
        .any(|(text, ty, _)| text == "int" && *ty == TT_TYPE));
}

#[test]
fn refined_core_words_receive_semantic_tokens_even_before_a_valid_parse() {
    let source = "typeDef Code = Option<i32> | Result<u64, string>;\nvar values: FixedList<i32, 4> = [];\nvar raw: Record = {};\nvar chosen: int = scope { match true { true => 1, false => 0 } };\nvar broken: int = raw as? int\n";
    let tokens = rendered_tokens(source);
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "typeDef" && *ty == TT_DECLARATION_KEYWORD),
        "{tokens:?}"
    );
    for name in ["FixedList", "Option", "Result", "Record", "i32", "u64"] {
        assert!(
            tokens
                .iter()
                .any(|(text, ty, _)| text == name && *ty == TT_TYPE),
            "{name}: {tokens:?}"
        );
    }
    for name in ["scope", "match"] {
        assert!(
            tokens
                .iter()
                .any(|(text, ty, _)| text == name && *ty == TT_KEYWORD),
            "{name}: {tokens:?}"
        );
    }
}

#[test]
fn encode_semantic_tokens_produces_lsp_relative_offsets() {
    let raw = vec![
        RawToken {
            line: 0,
            start_char: 4,
            length: 3,
            token_type: TT_KEYWORD,
            modifiers: 0,
        },
        RawToken {
            line: 0,
            start_char: 8,
            length: 2,
            token_type: TT_TYPE,
            modifiers: 0,
        },
        RawToken {
            line: 2,
            start_char: 1,
            length: 5,
            token_type: TT_FUNCTION,
            modifiers: 1,
        },
    ];
    let encoded = encode_semantic_tokens(&raw);
    assert_eq!(
        encoded
            .iter()
            .map(|t| (t.delta_line, t.delta_start))
            .collect::<Vec<_>>(),
        vec![(0, 4), (0, 4), (2, 1)]
    );
}

#[test]
fn keywords_and_types_inside_strings_and_comments_are_not_tokens() {
    let state = SparLanguageServer::analyze(TOKEN_FIXTURE, std::path::Path::new("."));
    for token in build_semantic_raw_tokens(&state) {
        // line index 4 is `var msg: str = "error and var inside string";`
        if token.line == 4 {
            assert!(
                token.start_char < 16 || token.start_char >= 40,
                "token inside string: {token:?}"
            );
        }
        // line index 5 is the comment line
        assert_ne!(token.line, 5, "token inside comment: {token:?}");
    }
    let tokens = rendered_tokens(TOKEN_FIXTURE);
    assert!(tokens
        .iter()
        .any(|(text, ty, _)| text == "var" && *ty == TT_DECLARATION_KEYWORD));
}

#[test]
fn builtin_types_and_functions_carry_default_library() {
    let source = concat!(
        "use pkg std::fs::{ writeText };\n",
        "function f(a: int) -> int { return a; };\n",
        "var n: int = int(value: \"1\");\n",
        "var m: int = f(a: 2);\n",
        "writeText(path: \"a\", content: \"b\");\n",
    );
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    let lines: Vec<&str> = source.split('\n').collect();
    let raw = build_semantic_raw_tokens(&state);
    let find = |name: &str, line: usize| -> Vec<(u32, u32)> {
        raw.iter()
            .filter(|t| t.line as usize == line)
            .filter(|t| {
                let text: String = lines[line]
                    .chars()
                    .skip(t.start_char as usize)
                    .take(t.length as usize)
                    .collect();
                text == name
            })
            .map(|t| (t.token_type, t.modifiers))
            .collect()
    };
    assert!(
        find("int", 1)
            .iter()
            .any(|(ty, m)| *ty == TT_TYPE && m & MOD_DEFAULT_LIBRARY != 0),
        "builtin type must be defaultLibrary: {:?}",
        find("int", 1)
    );
    assert!(
        find("int", 2)
            .iter()
            .any(|(ty, m)| *ty == TT_FUNCTION && m & MOD_DEFAULT_LIBRARY != 0),
        "int(...) call must be defaultLibrary: {:?}",
        find("int", 2)
    );
    assert!(
        find("f", 3)
            .iter()
            .all(|(_, m)| m & MOD_DEFAULT_LIBRARY == 0),
        "user fn must not be defaultLibrary"
    );
    assert!(
        find("writeText", 4)
            .iter()
            .any(|(ty, m)| *ty == TT_FUNCTION && m & MOD_DEFAULT_LIBRARY != 0),
        "std fn call must be defaultLibrary: {:?}",
        find("writeText", 4)
    );
}

#[test]
fn generic_type_arguments_and_type_parameters_are_typed() {
    let source = concat!(
        "struct Thing { n: int; };\n",
        "var xs: List<Thing> = [];\n",
        "function identity<T>(value: T) -> T { return value; };\n",
    );
    assert!(
        SparLanguageServer::analyze(source, std::path::Path::new("."))
            .ast
            .is_some(),
        "fixture must parse"
    );
    let tokens = rendered_tokens(source);
    // `Thing` appears as a declaration on line 1 and as a generic argument on line 2.
    let thing_types = tokens
        .iter()
        .filter(|(t, ty, _)| t == "Thing" && *ty == TT_TYPE)
        .count();
    assert_eq!(thing_types, 2, "tokens: {tokens:?}");
    // `List` is a built-in generic.
    assert!(tokens
        .iter()
        .any(|(t, ty, m)| t == "List" && *ty == TT_TYPE && m & MOD_DEFAULT_LIBRARY != 0));
    // Type parameter: declaration + parameter type + return type.
    let tp = tokens
        .iter()
        .filter(|(t, ty, _)| t == "T" && *ty == TT_TYPE_PARAMETER)
        .count();
    assert!(tp >= 3, "expected T tokens, got {tokens:?}");
}

#[test]
fn legend_appends_type_parameter_without_reordering() {
    assert_eq!(
        TOKEN_TYPES[19],
        SemanticTokenType::new("shellInterpolation")
    );
    assert_eq!(TOKEN_TYPES[20], SemanticTokenType::TYPE_PARAMETER);
    assert_eq!(TT_TYPE_PARAMETER, 20);
}

fn marked(source: &str) -> (String, usize) {
    let offset = source.find('|').expect("cursor marker");
    (source.replacen('|', "", 1), offset)
}

#[test]
fn local_names_include_params_locals_and_loop_bindings_in_scope() {
    let (source, offset) = marked(concat!(
        "function g(p: int, q: string) -> int {\n",
        "    var loc: int = 2;\n",
        "    for item in [1, 2] {\n",
        "        var inner: int = item;\n",
        "        return |;\n",
        "    };\n",
        "    return 0;\n",
        "};\n",
    ));
    let names: Vec<String> = local_names_at(&source, offset)
        .into_iter()
        .map(|n| n.name)
        .collect();
    for expected in ["p", "q", "loc", "item", "inner"] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected}: {names:?}"
        );
    }
}

#[test]
fn local_names_exclude_names_from_closed_blocks_and_other_functions() {
    let (source, offset) = marked(concat!(
        "function a(x: int) -> int { var hidden: int = 1; return x; };\n",
        "function b(y: int) -> int { return |; };\n",
    ));
    let names: Vec<String> = local_names_at(&source, offset)
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(names.contains(&"y".to_string()));
    assert!(!names.contains(&"x".to_string()), "{names:?}");
    assert!(!names.contains(&"hidden".to_string()), "{names:?}");
}

#[test]
fn scope_items_are_ranked_before_file_level_and_keywords() {
    let names = vec![ScopeName::new(
        "loc",
        ScopeNameKind::Variable,
        Some("int".into()),
    )];
    let items = scope_completion_items(&names);
    assert_eq!(items[0].label, "loc");
    assert_eq!(items[0].sort_text.as_deref(), Some("0_loc"));
    assert_eq!(items[0].detail.as_deref(), Some("int"));
    assert_eq!(
        with_tier(
            CompletionItem {
                label: "if".into(),
                ..Default::default()
            },
            9
        )
        .sort_text
        .as_deref(),
        Some("9_if")
    );
}

#[test]
fn call_context_reports_value_position_after_param_colon() {
    let ctx = context_from_marked("f(a: |)");
    let EditorContext::CallArguments { value_of, .. } = ctx else {
        panic!("expected call context")
    };
    assert_eq!(value_of.as_deref(), Some("a"));
    let ctx = context_from_marked("f(a: 1, |)");
    let EditorContext::CallArguments {
        value_of, supplied, ..
    } = ctx
    else {
        panic!("expected call context")
    };
    assert_eq!(value_of, None);
    assert_eq!(supplied, vec!["a".to_string()]);
}

#[test]
fn named_argument_items_follow_declared_parameter_order() {
    let signature = CallableSignature {
        name: "writeText".into(),
        params: vec![
            CallableParam {
                name: "path".into(),
                ty: "string".into(),
                has_default: false,
                default_repr: None,
            },
            CallableParam {
                name: "content".into(),
                ty: "string".into(),
                has_default: false,
                default_repr: None,
            },
            CallableParam {
                name: "mode".into(),
                ty: "string".into(),
                has_default: true,
                default_repr: Some("\"w\"".into()),
            },
        ],
        return_type: "void".into(),
        is_async: false,
        origin: None,
        argument_style: CallableArgumentStyle::Named,
    };
    let mut items = named_parameter_items(&signature, &[]);
    items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
    assert_eq!(
        items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["path:", "content:", "mode:"]
    );
    let mut items = named_parameter_items(&signature, &["path".to_string()]);
    items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
    assert_eq!(
        items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["content:", "mode:"]
    );
}

#[test]
fn value_items_prefer_locals_matching_the_parameter_type() {
    let names = vec![
        ScopeName::new("count", ScopeNameKind::Variable, Some("int".into())),
        ScopeName::new("label", ScopeNameKind::Variable, Some("string".into())),
    ];
    let items = value_items_for_type(&names, "string");
    assert_eq!(items[0].label, "label");
    assert!(items[0].sort_text.as_deref().unwrap() < items[1].sort_text.as_deref().unwrap());
}

#[test]
fn selective_import_context_reports_close_brace_when_from_is_missing() {
    let ctx = context_from_marked("use pkg std::fs::{ | };\n");
    let EditorContext::SelectiveImport {
        path,
        close_at,
        package,
        ..
    } = ctx
    else {
        panic!("expected import")
    };
    assert!(package);
    assert_eq!(path.as_deref(), Some("std/fs"));
    assert_eq!(close_at, Some("use pkg std::fs::{  ".len()));
    let ctx = context_from_marked("use pkg std::fs::{ | ");
    let EditorContext::SelectiveImport { close_at, .. } = ctx else {
        panic!("expected import")
    };
    assert_eq!(close_at, None);
}

#[test]
fn advertised_capabilities_use_wide_trigger_characters_and_v2_tag() {
    let caps = advertised_server_capabilities();
    let triggers = caps
        .completion_provider
        .unwrap()
        .trigger_characters
        .unwrap();
    for expected in [":", "{", ".", "(", ",", "\"", "/"] {
        assert!(
            triggers.contains(&expected.to_string()),
            "missing trigger {expected:?}"
        );
    }
    assert!(
        !triggers.contains(&" ".to_string()),
        "space trigger would fire after every space"
    );
    let signature = caps.signature_help_provider.unwrap();
    assert!(signature
        .trigger_characters
        .unwrap()
        .contains(&":".to_string()));
    assert_eq!(FOUNDATION_BUILD_TAG, "intelligence-core-v6");
}

#[test]
fn stdio_flag_may_repeat_because_clients_append_their_own() {
    // vscode-languageclient appends `--stdio` for TransportKind.stdio even when
    // the launch args already contain it.
    assert_eq!(
        startup_mode_from_args(["--stdio", "--stdio"]),
        Ok(StartupMode::Serve)
    );
    assert_eq!(startup_mode_from_args(["--stdio"]), Ok(StartupMode::Serve));
    assert_eq!(
        startup_mode_from_args(["--stdio", "--clientProcessId=1234"]),
        Ok(StartupMode::Serve)
    );
    assert!(startup_mode_from_args(["--stdio", "--bogus"]).is_err());
    assert!(startup_mode_from_args(["--version", "--stdio"]).is_ok());
}

#[test]
fn declaration_and_control_keywords_are_different_token_types() {
    let source = concat!(
        "export var a: int = 1;\n",
        "function f() -> int { if a > 0 { return 1; } return 0; };\n",
        "struct Thing { n: int; };\n",
    );
    let tokens = rendered_tokens(source);
    let ty = |word: &str| {
        tokens
            .iter()
            .find(|(text, _, _)| text == word)
            .map(|(_, ty, _)| *ty)
    };
    for word in ["export", "var", "function", "struct"] {
        assert_eq!(
            ty(word),
            Some(TT_DECLARATION_KEYWORD),
            "{word} should be a declaration keyword"
        );
    }
    for word in ["if", "return"] {
        assert_eq!(
            ty(word),
            Some(TT_KEYWORD),
            "{word} should be a control keyword"
        );
    }
}

#[test]
fn legend_appends_declaration_keyword() {
    assert_eq!(TOKEN_TYPES[20], SemanticTokenType::TYPE_PARAMETER);
    assert_eq!(
        TOKEN_TYPES[21],
        SemanticTokenType::new("declarationKeyword")
    );
    assert_eq!(TT_DECLARATION_KEYWORD, 21);
}

fn assert_symbols_valid(symbols: &[DocumentSymbol], path: &str) {
    let le = |a: Position, b: Position| (a.line, a.character) <= (b.line, b.character);
    for symbol in symbols {
        let here = format!("{path}/{}", symbol.name);
        assert!(!symbol.name.is_empty(), "empty symbol name under {path}");
        assert!(
            le(symbol.range.start, symbol.selection_range.start)
                && le(symbol.selection_range.end, symbol.range.end),
            "selectionRange must lie inside range for {here}: {:?} vs {:?}",
            symbol.range,
            symbol.selection_range
        );
        for child in symbol.children.iter().flatten() {
            assert!(
                le(symbol.range.start, child.range.start) && le(child.range.end, symbol.range.end),
                "child {} must lie inside parent range {here}",
                child.name
            );
        }
        assert_symbols_valid(symbol.children.as_deref().unwrap_or(&[]), &here);
    }
}

#[test]
fn document_symbol_ranges_always_contain_their_names_and_children() {
    // `struct Name {` and `function f` declarations carry a span covering only
    // their first token; VS Code throws unless selectionRange is inside range.
    let source = concat!(
        "struct Config {\n",
        "    aliases: int = 1;\n",
        "    prompt: string = \"x\";\n",
        "};\n",
        "function startup() -> __shell {\n",
        "    return __shell { pwd; };\n",
        "};\n",
        "struct Thing { n: int; };\n",
        "export var top: int = 1;\n",
    );
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    let symbols = document_symbols(&state);
    assert!(!symbols.is_empty());
    assert_symbols_valid(&symbols, "");
}

fn rendered_tokens_in(source: &str, dir: &std::path::Path) -> Vec<(u32, String, u32, u32)> {
    let state = SparLanguageServer::analyze(source, dir);
    let lines: Vec<&str> = source.split('\n').collect();
    build_semantic_raw_tokens(&state)
        .iter()
        .map(|token| {
            let text: String = lines[token.line as usize]
                .chars()
                .skip(token.start_char as usize)
                .take(token.length as usize)
                .collect();
            (token.line, text, token.token_type, token.modifiers)
        })
        .collect()
}

#[test]
fn imported_shell_functions_do_not_leak_tokens_onto_the_import_line() {
    // Imported items are spliced into the compiled AST with their original file's
    // byte positions; tokens built from them landed on this file's import lines.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.spar"),
        concat!(
            "function build(a: string) -> __shell {\n",
            "    return __shell {\n",
            "        echo \"${a}\";\n",
            "        ffmpeg -y -i in.mp4 out.mp4;\n",
            "    };\n",
            "};\n",
            "function other() -> int { return 1; };\n",
            "struct Widget { n: int; };\n",
        ),
    )
    .unwrap();
    let source =
        "use mod lib::{\n    build,\n    other\n};\nuse mod lib::Widget;\nvar n: int = other();\n";
    let state = SparLanguageServer::analyze(source, dir.path());
    assert!(state.ast.is_some(), "fixture must compile");
    let tokens = rendered_tokens_in(source, dir.path());

    for (line, text, token_type, _) in &tokens {
        if *line <= 4 {
            assert!(
                !is_shell_semantic_type(*token_type),
                "shell token {text:?} leaked onto import line {line}"
            );
        }
    }
    let kind = |line: u32, name: &str| {
        tokens
            .iter()
            .find(|t| t.0 == line && t.1 == name)
            .map(|t| t.2)
    };
    assert_eq!(kind(1, "build"), Some(TT_FUNCTION));
    assert_eq!(kind(2, "other"), Some(TT_FUNCTION));
    assert_eq!(kind(4, "Widget"), Some(TT_TYPE));
    assert_eq!(
        kind(5, "other"),
        Some(TT_FUNCTION),
        "the call site still resolves"
    );
}

const HUMAN_SOURCE: &str = concat!(
    "struct Human {\n",
    "    name: string = \"Unknown\";\n",
    "    age: int = 0;\n",
    "};\n",
    "var people: List<Human> = [\n",
    "    Human(name: \"Mike\", age: 5)\n",
    "];\n",
    "var person: Human = people[0];\n",
    "fn looper(people: List<Human>) -> int {\n",
    "    for person in people {\n",
    "        println(value: person.name);\n",
    "        return 6;\n",
    "    }\n",
    "    return 0;\n",
    "};\n",
);

fn position_of(source: &str, needle: &str, offset: usize) -> Position {
    let index = source.find(needle).expect("needle") + offset;
    byte_offset_to_lsp_position(source, index)
}

#[test]
fn custom_attribute_application_navigates_to_its_declaration() {
    let source = "#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };\n#[Route(path:\"/\")] fn ready() -> int { return 1; };";
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let use_site = position_of(source, "Route(path", 2);
    let location = definition_at(&uri, &state, use_site).expect("attribute declaration");
    assert_eq!(location.range.start.line, 0);
    let index = WorkspaceIndex::default();
    let target = semantic_target_at(&uri, &state, use_site, &index).expect("attribute target");
    assert_eq!(target.name, "Route");
    let occurrences = semantic_identifier_occurrences(&state, "Route");
    assert!(occurrences.iter().any(|(_, range)| range.start.line == 1));
    assert!(prepare_rename_at(&uri, &state, use_site, &index, None).is_some());
    let semantic = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(semantic.len(), 2, "{semantic:#?}");
}

#[test]
fn imported_custom_attribute_references_reach_the_declaration() {
    let root = tempfile::tempdir().unwrap();
    let provider_path = root.path().join("metadata.spar");
    let provider =
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };";
    std::fs::write(&provider_path, provider).unwrap();
    let consumer_path = root.path().join("main.spar");
    let consumer = "use mod metadata::Route; #[Route(path:\"/\")] fn ready() -> int { return 1; };";
    std::fs::write(&consumer_path, consumer).unwrap();
    let consumer_uri = Url::from_file_path(&consumer_path).unwrap();
    let provider_uri = Url::from_file_path(&provider_path).unwrap();
    let provider_state = SparLanguageServer::analyze(provider, root.path());
    let consumer_state = SparLanguageServer::analyze(consumer, root.path());
    assert!(
        consumer_state.errors.is_empty(),
        "{:#?}",
        consumer_state.errors
    );
    let mut index = WorkspaceIndex::default();
    index.replace_document(&provider_uri, &provider_state);
    index.replace_document(&consumer_uri, &consumer_state);
    let use_site = position_of(consumer, "Route(path", 2);
    let target = semantic_target_at(&consumer_uri, &consumer_state, use_site, &index).unwrap();
    assert_eq!(target.declaration.uri, provider_uri);
    assert!(prepare_rename_at(
        &consumer_uri,
        &consumer_state,
        use_site,
        &index,
        Some(root.path())
    )
    .is_some());
    assert_eq!(
        semantic_occurrences_in_document(&provider_uri, &provider_state, &target, &index).len(),
        1
    );
    let uses = semantic_occurrences_in_document(&consumer_uri, &consumer_state, &target, &index);
    assert_eq!(uses.len(), 2, "{uses:#?}");
}

#[test]
fn imported_decorator_application_references_its_definition() {
    let root = tempfile::tempdir().unwrap();
    let provider_path = root.path().join("provider.spar");
    let provider = "#[decorator] export fn add(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };";
    std::fs::write(&provider_path, provider).unwrap();
    let consumer_path = root.path().join("main.spar");
    let consumer =
        "use mod provider as p; #[decorator(p::add)] fn run(value: i32) -> i32 { return value; };";
    std::fs::write(&consumer_path, consumer).unwrap();
    let provider_uri = Url::from_file_path(&provider_path).unwrap();
    let consumer_uri = Url::from_file_path(&consumer_path).unwrap();
    let provider_state = SparLanguageServer::analyze(provider, root.path());
    let consumer_state = SparLanguageServer::analyze(consumer, root.path());
    assert!(
        consumer_state.errors.is_empty(),
        "{:#?}",
        consumer_state.errors
    );
    let mut index = WorkspaceIndex::default();
    index.replace_document(&provider_uri, &provider_state);
    index.replace_document(&consumer_uri, &consumer_state);
    let use_site = position_of(consumer, "p::add", 3);
    assert_eq!(
        definition_at(&consumer_uri, &consumer_state, use_site)
            .unwrap()
            .uri,
        provider_uri
    );
    let target = semantic_target_at(&consumer_uri, &consumer_state, use_site, &index).unwrap();
    assert_eq!(
        semantic_occurrences_in_document(&provider_uri, &provider_state, &target, &index).len(),
        1
    );
    assert_eq!(
        semantic_occurrences_in_document(&consumer_uri, &consumer_state, &target, &index).len(),
        1
    );
    assert!(prepare_rename_at(
        &consumer_uri,
        &consumer_state,
        use_site,
        &index,
        Some(root.path())
    )
    .is_some());
}

#[test]
fn aliased_custom_attribute_navigates_to_its_declaration() {
    let root = tempfile::tempdir().unwrap();
    let provider_path = root.path().join("metadata.spar");
    let provider =
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };";
    std::fs::write(&provider_path, provider).unwrap();
    let consumer_path = root.path().join("main.spar");
    let consumer =
        "use mod metadata::{Route as Page};\n#[Page(path:\"/\")] fn ready() -> int { return 1; };";
    std::fs::write(&consumer_path, consumer).unwrap();
    let other_path = root.path().join("other.spar");
    std::fs::write(&other_path, consumer).unwrap();
    let provider_uri = Url::from_file_path(&provider_path).unwrap();
    let consumer_uri = Url::from_file_path(&consumer_path).unwrap();
    let other_uri = Url::from_file_path(&other_path).unwrap();
    let provider_state = SparLanguageServer::analyze(provider, root.path());
    let consumer_state = SparLanguageServer::analyze(consumer, root.path());
    let other_state = SparLanguageServer::analyze(consumer, root.path());
    assert!(
        consumer_state.errors.is_empty(),
        "{:#?}",
        consumer_state.errors
    );
    let mut index = WorkspaceIndex::default();
    index.replace_document(&provider_uri, &provider_state);
    index.replace_document(&consumer_uri, &consumer_state);
    index.replace_document(&other_uri, &other_state);
    let use_site = position_of(consumer, "Page(path", 0);
    let target = semantic_target_at(&consumer_uri, &consumer_state, use_site, &index)
        .expect("attribute target");
    assert_eq!(
        definition_at(&consumer_uri, &consumer_state, use_site)
            .unwrap()
            .uri,
        provider_uri
    );
    assert_eq!(target.declaration.uri, consumer_uri);
    assert_eq!(target.name, "Page");
    assert_eq!(
        semantic_occurrences_in_document(&provider_uri, &provider_state, &target, &index).len(),
        0
    );
    assert!(semantic_occurrences_in_document(&other_uri, &other_state, &target, &index).is_empty());
    let uses = semantic_occurrences_in_document(&consumer_uri, &consumer_state, &target, &index);
    assert_eq!(uses.len(), 2, "{uses:#?}");
    assert_eq!(
        uses.iter()
            .filter(|occurrence| occurrence.role == SemanticOccurrenceRole::Declaration)
            .count(),
        1
    );
    assert!(is_valid_rename(
        index.find_by_id(&target.id.0),
        "LandingPage"
    ));
    assert!(prepare_rename_at(
        &consumer_uri,
        &consumer_state,
        use_site,
        &index,
        Some(root.path())
    )
    .is_some());
}

#[test]
fn definition_of_a_loop_variable_finds_the_loop_binding_not_the_global() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(HUMAN_SOURCE, std::path::Path::new("/workspace"));
    let use_site = position_of(HUMAN_SOURCE, "person.name", 1);
    let location = definition_at(&uri, &state, use_site).expect("definition");
    // line index 9 is `    for person in people {`; the global `var person` is line 7
    assert_eq!(
        location.range.start.line, 9,
        "jumped to {:?}",
        location.range
    );
}

#[test]
fn definition_of_a_parameter_finds_the_parameter() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(HUMAN_SOURCE, std::path::Path::new("/workspace"));
    let use_site = position_of(HUMAN_SOURCE, "in people {", 4);
    let location = definition_at(&uri, &state, use_site).expect("definition");
    assert_eq!(
        location.range.start.line, 8,
        "the parameter is declared on line 8: {:?}",
        location.range
    );
}

fn human_symbols() -> SymbolTable {
    let state = SparLanguageServer::analyze(HUMAN_SOURCE, std::path::Path::new("/workspace"));
    state.effective_symbols().expect("symbols").clone()
}

fn member_labels(source_with_marker: &str) -> Option<Vec<String>> {
    let (source, offset) = marked(source_with_marker);
    typed_member_items(&source, offset, &human_symbols())
        .map(|items| items.into_iter().map(|item| item.label).collect())
}

fn assert_human_member_labels(labels: Option<Vec<String>>) {
    let labels = labels.expect("Human member completions");
    assert!(
        labels.starts_with(&["name".into(), "age".into()]),
        "{labels:?}"
    );
    for method in ["toString", "typeName"] {
        assert!(labels.iter().any(|label| label == method), "{labels:?}");
    }
    for out_of_scope in ["people", "person", "looper"] {
        assert!(
            !labels.iter().any(|label| label == out_of_scope),
            "{labels:?}"
        );
    }
}

#[test]
fn member_completion_after_a_loop_variable_inside_call_arguments() {
    // The screenshot case: `person` is a `for` binding over List<Human>.
    let source = HUMAN_SOURCE.replace("println(value: person.name);", "println(value: person.|);");
    assert_human_member_labels(member_labels(&source));
}

#[test]
fn member_completion_filters_nothing_for_a_partial_member_name() {
    let source = HUMAN_SOURCE.replace(
        "println(value: person.name);",
        "println(value: person.na|);",
    );
    assert_human_member_labels(member_labels(&source));
}

#[test]
fn member_completion_through_parameters_locals_and_index_chains() {
    let params = HUMAN_SOURCE.replace(
        "return 6;",
        "var h: Human = person;\n        var s: string = h.|;\n        return 6;",
    );
    assert_human_member_labels(member_labels(&params));

    let inferred = HUMAN_SOURCE.replace(
        "return 6;",
        "var g = people[0];\n        var s: string = g.|;\n        return 6;",
    );
    assert_human_member_labels(member_labels(&inferred));

    let indexed = HUMAN_SOURCE.replace(
        "return 0;\n};",
        "var x: string = people[0].|;\n    return 0;\n};",
    );
    assert_human_member_labels(member_labels(&indexed));
}

const HUMAN_IMPL_SOURCE: &str = concat!(
    "struct Human {\n",
    "    name: string = \"Unknown\";\n",
    "    age: int = 0;\n",
    "};\n",
    "impl Human {\n",
    "    function greet(self) -> string {\n",
    "        return self.name;\n",
    "    };\n",
    "};\n",
);

#[test]
fn member_completion_after_self_inside_an_impl_method_offers_receiver_fields() {
    // `self` has no `: Type` annotation in source (its type is the impl's
    // own receiver type), so it needs its own recognition in
    // `local_names_at` (scope_completion.rs) distinct from ordinary
    // `name: Type` parameter parsing.
    let state = SparLanguageServer::analyze(HUMAN_IMPL_SOURCE, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols").clone();
    let (source, offset) = marked(&HUMAN_IMPL_SOURCE.replace("self.name", "self.|"));
    let labels = typed_member_items(&source, offset, &symbols)
        .map(|items| items.into_iter().map(|item| item.label).collect::<Vec<_>>());
    assert_human_member_labels(labels);
}

const HUMAN_MUT_IMPL_SOURCE: &str = concat!(
    "struct Human {\n",
    "    name: string = \"Unknown\";\n",
    "    age: int = 0;\n",
    "};\n",
    "impl Human {\n",
    "    function rename(mut self, next: string) -> void {\n",
    "        self.name = next;\n",
    "    };\n",
    "};\n",
);

#[test]
fn member_completion_after_mut_self_inside_an_impl_method_offers_receiver_fields() {
    // Same gap as plain `self` above, but for a mutable receiver: `mut self`
    // puts `mut` as the first token after `(`, not `self` itself, so the
    // "self is the very first param token" check needs to look one token
    // further when `mut` precedes it.
    let state =
        SparLanguageServer::analyze(HUMAN_MUT_IMPL_SOURCE, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols").clone();
    let (source, offset) = marked(&HUMAN_MUT_IMPL_SOURCE.replace("self.name = next", "self.|"));
    let labels = typed_member_items(&source, offset, &symbols)
        .map(|items| items.into_iter().map(|item| item.label).collect::<Vec<_>>());
    assert_human_member_labels(labels);
}

#[test]
fn member_completion_on_a_list_offers_no_fields() {
    let source = HUMAN_SOURCE.replace("return 0;\n};", "var x: int = people.|;\n    return 0;\n};");
    // A list has no fields (the element's fields are not its own), but it does
    // have the built-in list methods.
    let labels = member_labels(&source).expect("member access");
    assert!(labels.contains(&"length".to_string()), "{labels:?}");
    assert!(!labels.contains(&"name".to_string()), "{labels:?}");
}

#[test]
fn member_completion_ignores_numbers_and_spreads() {
    let (source, offset) = marked("var f: float = 1.|;");
    assert!(typed_member_items(&source, offset, &human_symbols()).is_none());
    let (source, offset) = marked("var xs: List<int> = [...|];");
    assert!(typed_member_items(&source, offset, &human_symbols()).is_none());
}

#[test]
fn task12_nested_named_struct_member_completion_uses_compiler_field_semantics() {
    let source = r#"
struct Address {
    country: string = "Nigeria";
    city: string = "Awka";
};
struct User {
    name: string = "Mike";
    address: Address = Address();
};
fn demo(user: User) -> string {
    return user.address.city;
};
"#;
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols");
    let probe = source.replace("user.address.city", "user.address.");
    let offset = probe.find("user.address.").unwrap() + "user.address.".len();
    let items = typed_member_items(&probe, offset, symbols).expect("member completion");
    let labels = items.into_iter().map(|item| item.label).collect::<Vec<_>>();
    assert!(labels.contains(&"country".to_string()), "{labels:?}");
    assert!(labels.contains(&"city".to_string()), "{labels:?}");
}

#[test]
fn task12_type_display_uses_option_and_record_not_struct() {
    assert_eq!(
        format_spar_type(&SparType::Applied {
            name: "Option".into(),
            arguments: vec![SparType::Named("Address".into())],
        }),
        "Option<Address>"
    );
    assert_eq!(format_spar_type(&SparType::InlineRecord), "Record");
}

#[test]
fn task12_keyword_completion_prefers_fn_and_does_not_offer_removed_section_keyword() {
    let labels = keyword_items()
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert!(labels.contains(&"fn".to_string()), "{labels:?}");
    assert!(labels.contains(&"struct".to_string()), "{labels:?}");
    assert!(!labels.contains(&"section".to_string()), "{labels:?}");
}

#[test]
fn task12_builtin_member_completion_covers_primitives_and_map() {
    let source = r#"
fn demo() -> void {
    var count: int = 1;
    var flags: Map<string, bool> = {};
};
"#;
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols");
    let int_probe = source.replace("};\n", "    count.\n};\n");
    let int_offset = int_probe.find("count.").unwrap() + "count.".len();
    let int_items = typed_member_items(&int_probe, int_offset, symbols).expect("int members");
    assert!(
        !int_items.is_empty(),
        "int native methods should be completed"
    );

    let map_probe = source.replace("};\n", "    flags.\n};\n");
    let map_offset = map_probe.find("flags.").unwrap() + "flags.".len();
    let map_items = typed_member_items(&map_probe, map_offset, symbols).expect("map members");
    let labels = map_items
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert!(labels.contains(&"get".to_string()), "{labels:?}");
    assert!(labels.contains(&"insert".to_string()), "{labels:?}");
}

#[test]
fn fixed_list_completion_matches_executable_methods() {
    let source = "fn demo() -> void { var mut values: FixedList<int, 3> = [1, 2, 3]; };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols");
    let probe = source.replace("};", "values.\n};");
    let offset = probe.find("values.").unwrap() + "values.".len();
    let labels = typed_member_items(&probe, offset, symbols)
        .expect("fixed list members")
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    for name in [
        "len", "isEmpty", "get", "first", "last", "contains", "map", "filter", "sorted", "set",
    ] {
        assert!(
            labels.contains(&name.to_string()),
            "missing {name}: {labels:?}"
        );
    }
    for name in ["append", "insert", "remove", "pop", "clear"] {
        assert!(
            !labels.contains(&name.to_string()),
            "invalid {name}: {labels:?}"
        );
    }

    let immutable = source.replace("var mut values", "var values");
    let immutable_state =
        SparLanguageServer::analyze(&immutable, std::path::Path::new("/workspace"));
    let immutable_probe = immutable.replace("};", "values.\n};");
    let offset = immutable_probe.find("values.").unwrap() + "values.".len();
    let labels = typed_member_items(
        &immutable_probe,
        offset,
        immutable_state
            .effective_symbols()
            .expect("immutable symbols"),
    )
    .expect("immutable fixed list members")
    .into_iter()
    .map(|item| item.label)
    .collect::<Vec<_>>();
    assert!(!labels.contains(&"set".to_string()), "{labels:?}");

    let generic = "fn demo<const N: int>(values: FixedList<int, N>) -> void { values. };";
    let state = SparLanguageServer::analyze(generic, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("generic symbols");
    let offset = generic.find("values.").unwrap() + "values.".len();
    let items = typed_member_items(generic, offset, symbols).expect("generic fixed list members");
    let mapped = items.iter().find(|item| item.label == "map").expect("map");
    assert!(
        mapped
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("FixedList<U, N>")),
        "{mapped:?}"
    );
}

#[test]
fn string_parse_completion_has_typed_result_and_error() {
    let source = "fn demo() -> void { var text: string = \"123\"; text. };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let offset = source.find("text.").unwrap() + "text.".len();
    let items = typed_member_items(source, offset, state.effective_symbols().expect("symbols"))
        .expect("string members");
    let parse = items
        .iter()
        .find(|item| item.label == "parse")
        .expect("parse method");
    assert!(
        parse
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("Result<T, ParseError>")),
        "{parse:?}"
    );
    assert!(parse.documentation.is_some(), "{parse:?}");

    let call_source =
        "fn demo() -> void { var text: string = \"123\"; var result = text.parse<i32>(); };";
    let call_state = SparLanguageServer::analyze(call_source, std::path::Path::new("/workspace"));
    let symbols = call_state.effective_symbols().expect("call symbols");
    let map = typed_map_of(
        call_state.ast.as_ref().expect("call program"),
        symbols,
        call_source.len(),
    );
    let hover = member_hover(
        &call_state,
        symbols,
        &map,
        call_source.find(".parse").unwrap() + 3,
    )
    .expect("parse hover");
    assert!(hover.contains("Result<T, ParseError>"), "{hover}");
    assert!(hover.contains("Malformed input"), "{hover}");
}

#[test]
fn task12_native_method_signature_help_uses_resolved_receiver_generics() {
    let source = r#"
fn demo() -> void {
    var mut values: Map<string, bool> = {};
};
"#;
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let index = WorkspaceIndex::default();
    let call = source.replace("};\n", "    values.get(\n};\n");
    let offset = call.find("values.get(").unwrap() + "values.get(".len();
    let help = signature_help_at(&state, &index, &uri, &call, offset)
        .expect("native method signature help");
    assert!(
        help.signatures[0]
            .label
            .contains("get(key: string) -> Option<bool>"),
        "{:?}",
        help.signatures[0].label
    );
}

#[test]
fn one_broken_statement_does_not_recolor_the_rest_of_the_file() {
    // While typing `person.` the file does not parse. Everything outside that one
    // statement must keep its full semantic tokens (this is what caused the
    // whole-file color flip while typing).
    let broken = HUMAN_SOURCE.replace("println(value: person.name);", "println(value: person.);");
    let state = SparLanguageServer::analyze(&broken, std::path::Path::new("."));
    assert!(state.ast.is_none(), "fixture must not parse");
    let tokens = rendered_tokens(&broken);
    let has = |text: &str, ty: u32| {
        tokens
            .iter()
            .any(|(t, token_type, _)| t == text && *token_type == ty)
    };
    assert!(
        has("looper", TT_FUNCTION),
        "function declaration lost: {tokens:?}"
    );
    assert!(has("people", TT_PARAMETER), "parameter lost");
    assert!(has("Human", TT_TYPE), "type reference lost");
    assert!(has("name", TT_PROPERTY), "type field lost");
    assert!(has("var", TT_DECLARATION_KEYWORD));
}

#[test]
fn several_broken_statements_still_leave_the_healthy_ones_colored() {
    let broken = HUMAN_SOURCE
        .replace("println(value: person.name);", "println(value: person.);")
        .replace("var person: Human = people[0];", "var person: Human = ;");
    let tokens = rendered_tokens(&broken);
    assert!(
        tokens
            .iter()
            .any(|(t, ty, _)| t == "looper" && *ty == TT_FUNCTION),
        "{tokens:?}"
    );
    assert!(tokens
        .iter()
        .any(|(t, ty, _)| t == "Human" && *ty == TT_TYPE));
}

#[test]
fn references_to_a_type_include_uses_inside_type_annotations() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(HUMAN_SOURCE, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let target = semantic_target_at(
        &uri,
        &state,
        position_of(HUMAN_SOURCE, "struct Human", 7),
        &index,
    )
    .expect("target");
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    // declaration + `List<Human>` (global) + `Human(...)` constructor call +
    // `var person: Human` + `List<Human>` (parameter)
    assert_eq!(occurrences.len(), 5, "{occurrences:?}");
}

#[test]
fn removed_task_bracket_syntax_reports_the_migration_hint_and_offers_a_quick_fix() {
    let source = "task [Build] { run { true; }; };\n";
    let path = std::path::Path::new("/tmp/spar-ls-task-quickfix.spar");
    let uri = Url::from_file_path(path).unwrap();
    let state = SparLanguageServer::analyze_path(source, path);

    let diagnostics = state.diagnostics();
    let removed = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.contains("task [Name] is removed"))
        .unwrap_or_else(|| panic!("missing migration diagnostic: {diagnostics:?}"));

    let actions = task_bracket_quick_fixes(&state, &uri, std::slice::from_ref(removed));
    assert_eq!(actions.len(), 1);
    let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
        panic!("expected a CodeAction");
    };
    assert_eq!(action.title, "Remove brackets: task Build");
    let edits = &action.edit.as_ref().unwrap().changes.as_ref().unwrap()[&uri];
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "Build");
    assert_eq!(edits[0].range.start.character, 5);
    assert_eq!(edits[0].range.end.character, 12);

    // Unrelated diagnostics produce no quick-fix.
    let unrelated = Diagnostic {
        message: "something else".into(),
        ..Diagnostic::default()
    };
    assert!(task_bracket_quick_fixes(&state, &uri, &[unrelated]).is_empty());
}

#[test]
fn removed_shell_field_reports_the_migration_hint() {
    let source = "task B { shell: [\"sh\"]; run { true; }; };\n";
    let state =
        SparLanguageServer::analyze_path(source, std::path::Path::new("/tmp/spar-ls-shell.spar"));
    assert!(
        state
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("use run bash { ... } to select a shell")),
        "{:?}",
        state.diagnostics()
    );
}

fn local_name_list(marked_source: &str) -> Vec<String> {
    let (source, offset) = marked(marked_source);
    local_names_at(&source, offset)
        .into_iter()
        .map(|n| n.name)
        .collect()
}

#[test]
fn locals_are_found_while_typing_inside_a_string_interpolation() {
    let names = local_name_list(concat!(
        "function f(p: string) -> string {\n",
        "    var local: string = p;\n",
        "    var s: string = \"hi ${|\n",
        "    return s;\n",
        "};\n",
    ));
    for expected in ["p", "local"] {
        assert!(
            names.contains(&expected.to_string()),
            "missing {expected}: {names:?}"
        );
    }
}

#[test]
fn locals_are_found_inside_an_unfinished_native_run_body() {
    let names = local_name_list(concat!(
        "task T {\n",
        "    run {\n",
        "        var enx: string = \"a\";\n",
        "        echo \"${|\n",
        "    };\n",
        "};\n",
    ));
    assert!(names.contains(&"enx".to_string()), "{names:?}");
}

#[test]
fn completion_is_offered_inside_string_interpolation_but_not_plain_strings() {
    let (source, offset) = marked("var a: string = \"hi ${|\";\n");
    assert!(!matches!(
        editor_context(&source, None, offset),
        EditorContext::Suppressed
    ));
    let (source, offset) = marked("var a: string = \"hi |\";\n");
    assert!(matches!(
        editor_context(&source, None, offset),
        EditorContext::Suppressed
    ));
    let (source, offset) = marked("var a: string = \"${b} and |\";\n");
    assert!(matches!(
        editor_context(&source, None, offset),
        EditorContext::Suppressed
    ));
}

#[test]
fn a_file_with_a_broken_line_still_offers_its_symbols() {
    let source = "var top: string = \"x\";\n\nfunction helper(n: string) -> string {\n    return n;\n};\n\nvar broken: int = ;\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    assert!(state.symbols.is_none(), "the file itself must not compile");
    let symbols = state.effective_symbols().expect("repaired symbols");
    assert!(symbols.globals.contains_key("top"));
    assert!(symbols.functions.contains_key("helper"));
}

#[test]
fn incomplete_imported_enum_in_function_keeps_completion_symbols_on_cold_open() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("policy.spar"),
        "export enum PastePolicy { ConfirmMultiline, AlwaysConfirm, NeverConfirm };\n",
    )
    .unwrap();
    let source = "use mod policy::{PastePolicy};\nfn configure() -> PastePolicy { return PastePolicy::; };\n";
    let state = SparLanguageServer::analyze_path(source, &temp.path().join("config.spar"));
    assert!(state.symbols.is_none(), "source should be incomplete");
    assert!(state.effective_symbols().is_some(), "{:#?}", state.errors);
    assert!(state
        .effective_symbols()
        .unwrap()
        .enums
        .contains_key("PastePolicy"));
}

#[tokio::test]
async fn incomplete_imported_enum_completion_is_focused_on_cold_open() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("policy.spar"),
        "export enum PastePolicy { ConfirmMultiline, AlwaysConfirm, NeverConfirm };\n",
    )
    .unwrap();
    let uri = Url::from_file_path(temp.path().join("config.spar")).unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    for (suffix, expected) in [
        (
            "",
            vec!["ConfirmMultiline", "AlwaysConfirm", "NeverConfirm"],
        ),
        ("N", vec!["NeverConfirm"]),
    ] {
        let source = format!(
            "use mod policy::{{PastePolicy}};\nfn configure() -> PastePolicy {{ return PastePolicy::{suffix}; }};\n"
        );
        server.documents.lock().await.insert(
            uri.clone(),
            SparLanguageServer::analyze_path(&source, &temp.path().join("config.spar")),
        );
        let offset = source.find("PastePolicy::").unwrap() + "PastePolicy::".len() + suffix.len();
        let response = server
            .completion_raw(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: byte_offset_to_lsp_position(&source, offset),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .unwrap()
            .unwrap();
        let CompletionResponse::Array(items) = response else {
            panic!("expected completion array")
        };
        let mut labels = items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        let mut expected = expected;
        labels.sort_unstable();
        expected.sort_unstable();
        assert_eq!(labels, expected, "source: {source}");
    }
}

#[tokio::test]
async fn named_enum_argument_completion_prefers_values_over_generic_keywords() {
    let source = "enum PastePolicy { ConfirmMultiline, NeverConfirm }; fn choose(policy: PastePolicy) -> void {}; fn main() -> void { choose(policy: ); };";
    let uri = Url::parse("file:///workspace/config.spar").unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    server.documents.lock().await.insert(
        uri.clone(),
        SparLanguageServer::analyze(source, std::path::Path::new("/workspace")),
    );
    let offset = source.rfind("policy: ").unwrap() + "policy: ".len();
    let response = server
        .completion_raw(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: byte_offset_to_lsp_position(source, offset),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        })
        .await
        .unwrap()
        .unwrap();
    let CompletionResponse::Array(items) = response else {
        panic!("expected completion array")
    };
    let labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        vec!["PastePolicy::ConfirmMultiline", "PastePolicy::NeverConfirm"]
    );
}

#[test]
fn a_native_shell_lex_error_is_reported_on_its_real_line() {
    let source = "var a: int = 1;\n\ntask T {\n    run {\n        echo one;\n        #!/usr/bin/env bash\n    };\n};\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("."));
    let diagnostic = state
        .diagnostics()
        .into_iter()
        .find(|d| d.message.contains("unexpected character"))
        .expect("lex diagnostic");
    assert_eq!(diagnostic.range.start.line, 5, "{diagnostic:?}");
}

#[test]
fn task26_method_definition_hover_and_occurrences_use_owner_identity() {
    let source = r#"
struct User { name: string = "Obi"; };
impl User {
    function label(self, prefix: string) -> string { return prefix + self.name; };
};
struct Team { name: string = "Core"; };
impl Team {
    function label(self, prefix: string) -> string { return prefix + self.name; };
};
function demo() -> string {
    var user: User = User();
    var team: Team = Team();
    var first: string = user.label(prefix: "Ms ");
    var second: string = team.label(prefix: "Team ");
    return first + second;
};
"#;
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let call_byte = source.find("user.label").unwrap() + "user.".len();
    let pos = byte_offset_to_lsp_position(source, call_byte);
    let symbol = method_symbol_at_position(&uri, &state, pos, &index).expect("method symbol");
    assert_eq!(symbol.semantic_path, "User::label");

    let definition = indexed_definition_at(&uri, &state, pos, &index).expect("method definition");
    assert_eq!(definition.uri, uri);
    assert_eq!(definition.range, symbol.selection_range);

    let hover = indexed_method_hover_at(&uri, &state, pos, &index).expect("method hover");
    assert!(hover.contains("User::label"));
    assert!(hover.contains("label(prefix: string) -> string"));

    let target = semantic_target_at(&uri, &state, pos, &index).expect("semantic target");
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(
        occurrences.len(),
        2,
        "User::label declaration + user.label call only; Team::label must stay separate"
    );
    assert!(is_valid_rename(Some(symbol), "displayLabel"));
}

#[test]
fn indexed_method_hover_includes_leading_documentation() {
    let source = "struct Clock { value: int; };\nimpl Clock {\n    /// Reads the system clock.\n    fn now() -> Clock { return Clock(value: 1); };\n};\n";
    let provider_path = std::path::Path::new("/workspace/clock.spar");
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let uri = Url::from_file_path(provider_path).unwrap();
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let symbol = index
        .methods_for_owner(&uri, "Clock")
        .into_iter()
        .find(|method| method.name == "now")
        .expect("Clock.now");
    assert_eq!(
        symbol.documentation.as_deref(),
        Some("Reads the system clock.")
    );
}

#[test]
fn task26_closure_parameter_definition_references_rename_and_hover_are_local() {
    let source = "var transform: fn(value: int) -> int = |value: int| value + 1;\n";
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let use_byte = source.rfind("value + 1").unwrap();
    let pos = byte_offset_to_lsp_position(source, use_byte);
    let definition =
        indexed_definition_at(&uri, &state, pos, &index).expect("closure parameter definition");
    // `fn(value: int) -> int` in the type annotation now also spells
    // "value: int" (named function-type parameters), so the first match is
    // no longer the closure's own parameter — that's the last one, inside
    // `|value: int| ...`.
    let decl_byte = source.rfind("value: int").unwrap();
    assert_eq!(
        definition.range.start,
        byte_offset_to_lsp_position(source, decl_byte)
    );

    let target = semantic_target_at(&uri, &state, pos, &index).expect("closure target");
    assert!(target.local_decl_byte.is_some());
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(
        occurrences.len(),
        2,
        "closure parameter declaration + body use"
    );

    let hover = local_binding_hover_at(&state, pos).expect("closure binding hover");
    assert!(hover.contains("(local binding) value: int"));
    assert!(is_valid_rename(None, "item"));
}

#[test]
fn task27_structured_pipe_completion_filters_by_piped_input_type() {
    let marked = r#"
struct User { name: string = "Obi"; };
function keepUsers(values: List<User>) -> List<User> { return values; };
function takeUsers(values: List<User>, limit: int) -> List<User> { return values; };
function takeInts(values: List<int>, limit: int) -> List<int> { return values; };
var users: List<User> = [];
var result: List<User> = users | keepUsers() | ta<CURSOR>
"#;
    let offset = marked.find("<CURSOR>").unwrap();
    let source = marked.replace("<CURSOR>", "");
    let state = SparLanguageServer::analyze(&source, std::path::Path::new("/workspace"));
    let symbols = state
        .effective_symbols()
        .expect("symbols survive incomplete pipe stage");
    let items = structured_pipe_completion_items(&source, offset, symbols, true, None)
        .expect("structured pipe completion context");
    let labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"takeUsers"), "{labels:?}");
    assert!(!labels.contains(&"takeInts"), "{labels:?}");
    let users = items.iter().find(|item| item.label == "takeUsers").unwrap();
    assert_eq!(users.insert_text.as_deref(), Some("takeUsers(${1:limit})"));
    assert!(users
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("List<User>"));
}

#[test]
fn unified_pipe_completion_uses_scope_result_and_ignores_logical_or() {
    let marked = r#"
fn double(value: int) -> int { return value * 2; };
fn identity<T>(value: T) -> T { return value; };
fn stringify(value: string) -> string { return value; };
fn main() -> int { return scope { var local: int = 3; local } | <CURSOR>double(); };
"#;
    let offset = marked.find("<CURSOR>").unwrap();
    let source = marked.replace("<CURSOR>", "");
    let state = SparLanguageServer::analyze(&source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().unwrap();
    let items = structured_pipe_completion_items(&source, offset, symbols, true, None).unwrap();
    let labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"double"), "{labels:?}");
    assert!(labels.contains(&"identity"), "{labels:?}");
    assert!(!labels.contains(&"stringify"), "{labels:?}");
    let double = items.iter().find(|item| item.label == "double").unwrap();
    let identity = items.iter().find(|item| item.label == "identity").unwrap();
    assert!(double.sort_text < identity.sort_text);
    assert_eq!(
        infer_pipeline_prefix_type(
            "scope { var local: int = 3; local }",
            &source,
            offset,
            symbols
        ),
        Some(SparType::Int)
    );
    assert_eq!(
        strip_pipeline_assignment_prefix("var result = scope { var local: int = 3; local }"),
        "scope { var local: int = 3; local }"
    );

    let logical = "fn main() -> bool { return true || false; };";
    let logical_offset = logical.find("||").unwrap() + 1;
    assert!(
        structured_pipe_completion_items(logical, logical_offset, symbols, true, None).is_none()
    );
}

#[test]
fn pipe_completion_uses_compiler_union_and_any_compatibility() {
    let marked = "fn acceptsCode(value: int | string) -> int { return 1; };\n\
                  fn acceptsAny(value: Any) -> int { return 2; };\n\
                  fn onlyBool(value: bool) -> int { return 3; };\n\
                  var code: int = 1;\n\
                  var result: int = code | <CURSOR>acceptsCode();";
    let offset = marked.find("<CURSOR>").unwrap();
    let source = marked.replace("<CURSOR>", "");
    let state = SparLanguageServer::analyze(&source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let items = structured_pipe_completion_items(
        &source,
        offset,
        state.effective_symbols().unwrap(),
        true,
        None,
    )
    .unwrap();
    let labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"acceptsCode"), "{labels:?}");
    assert!(labels.contains(&"acceptsAny"), "{labels:?}");
    assert!(!labels.contains(&"onlyBool"), "{labels:?}");

    let records = SparLanguageServer::analyze(
        "fn takesRecords(values: List<Record>) -> int { return 1; };",
        std::path::Path::new("/workspace"),
    );
    let entry = records
        .effective_symbols()
        .unwrap()
        .functions
        .get("takesRecords")
        .unwrap();
    assert!(pipeline_function_result(entry, &SparType::Named("Record".into())).is_some());
}

#[test]
fn pipeline_operator_hover_reports_each_compiler_checked_intermediate_type() {
    let source = concat!(
        "fn double(value: int) -> int { return value * 2; };\n",
        "fn label(value: int) -> string { return \"ok\"; };\n",
        "fn main() -> string { var base: int = 2; return base | double() | label(); };\n",
    );
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let symbols = state.effective_symbols().unwrap();
    let first = source.find("| double").unwrap();
    let second = source.find("| label").unwrap();
    let first_hover = pipeline_operator_hover_at(&state, symbols, first).unwrap();
    let second_hover = pipeline_operator_hover_at(&state, symbols, second).unwrap();
    assert!(
        first_hover.contains("pipeline result: int"),
        "{first_hover}"
    );
    assert!(
        second_hover.contains("pipeline result: string"),
        "{second_hover}"
    );
}

#[tokio::test]
async fn pipeline_hover_tracks_repeated_document_updates() {
    let uri = Url::parse("file:///workspace/pipeline-hover.spar").unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let original =
        "fn keep(value: int) -> int { return value; }; fn main() -> int { return 2 | keep(); };";
    server.documents.lock().await.insert(
        uri.clone(),
        SparLanguageServer::analyze(original, std::path::Path::new("/workspace")),
    );
    assert!(hover_text(server, &uri, original, "|")
        .await
        .unwrap()
        .contains("pipeline result: int"));

    let updated = "fn keep(value: string) -> string { return value; }; fn main() -> string { return \"x\" | keep(); };";
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: updated.to_string(),
            }],
        })
        .await;
    wait_for_document_version(server, &uri, 2).await;
    assert!(hover_text(server, &uri, updated, "|")
        .await
        .unwrap()
        .contains("pipeline result: string"));
}

#[tokio::test]
async fn unsaved_refinement_document_updates_editor_intelligence_together() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("library.spar"),
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; }; export fn bump(value: int) -> int { return value + 1; };",
    )
    .unwrap();
    let uri = Url::from_file_path(root.path().join("unsaved.spar")).unwrap();
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let source = |literal: &str, stage: &str| {
        format!(
            "use mod library as lib;\n\
             typeDef Choice = int | string;\n\
             fn identity<T>(value: T) -> T {{ return value; }};\n\
             fn double(value: int) -> int {{ return value * 2; }};\n\
             fn measure(value: string) -> int {{ return 3; }};\n\
             #[allow(unusedVariable)] #[lib::Route(path:\"/\")] fn main() -> int {{\n\
                 var inferred = scope {{ var inner = {literal}; inner }};\n\
                 var choice: Choice = inferred;\n\
                 var piped = inferred | identity() | {stage}();\n\
                 return lib::bump(value: piped);\n\
             }};\n"
        )
    };

    async fn check(
        server: &SparLanguageServer,
        uri: &Url,
        source: &str,
        version: i32,
        inferred_type: &str,
        expected_stage: &str,
        excluded_stage: &str,
    ) {
        let docs = server.documents.lock().await;
        let state = docs.get(uri).unwrap();
        assert_eq!(state.version, Some(version));
        assert!(state.errors.is_empty(), "{:#?}", state.errors);
        assert!(state.effective_symbols().is_some());
        drop(docs);

        let inferred = hover_text(server, uri, source, "var inferred")
            .await
            .expect("inferred local hover");
        assert!(
            inferred.contains(&format!("inferred: {inferred_type}")),
            "{inferred}"
        );
        let pipe = hover_text(server, uri, source, "inferred |")
            .await
            .expect("intermediate pipe hover");
        assert!(
            pipe.contains(&format!("pipeline result: {inferred_type}")),
            "{pipe}"
        );
        let imported = hover_text(server, uri, source, "lib::bump")
            .await
            .expect("imported function hover");
        assert!(imported.contains("bump"), "{imported}");
        let attribute = hover_text(server, uri, source, "lib::Route")
            .await
            .expect("custom attribute hover");
        assert!(attribute.contains("path: string"), "{attribute}");
        let union = hover_text(server, uri, source, "Choice")
            .await
            .expect("union alias hover");
        assert!(union.contains("typeDef Choice = int | string"), "{union}");

        let completion_offset = source.find("inferred | identity").unwrap() + "inferred | ".len();
        let completion = server
            .completion_raw(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: byte_offset_to_lsp_position(source, completion_offset),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .unwrap()
            .expect("pipe completion");
        let CompletionResponse::Array(items) = completion else {
            panic!("expected completion array")
        };
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"identity"), "{labels:?}");
        assert!(labels.contains(&expected_stage), "{labels:?}");
        assert!(!labels.contains(&excluded_stage), "{labels:?}");

        let hints = server
            .inlay_hint(InlayHintParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                range: Range::new(Position::new(0, 0), Position::new(u32::MAX, u32::MAX)),
                work_done_progress_params: Default::default(),
            })
            .await
            .unwrap()
            .expect("inferred type hints");
        let inferred_end = source.find("inferred =").unwrap() + "inferred".len();
        let inferred_position = byte_offset_to_lsp_position(source, inferred_end);
        assert!(hints.iter().any(|hint| {
            hint.position == inferred_position
                && matches!(&hint.label, InlayHintLabel::String(label) if label == &format!(": {inferred_type}"))
        }), "{hints:#?}");

        let actions = server
            .code_action(CodeActionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                range: Range::new(inferred_position, inferred_position),
                context: CodeActionContext {
                    diagnostics: vec![],
                    only: None,
                    trigger_kind: None,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap()
            .expect("explicit type action");
        let CodeActionOrCommand::CodeAction(action) = &actions[0] else {
            panic!("expected code action")
        };
        let DocumentChanges::Edits(edits) = action
            .edit
            .as_ref()
            .unwrap()
            .document_changes
            .as_ref()
            .unwrap()
        else {
            panic!("expected versioned edit")
        };
        assert_eq!(edits[0].text_document.version, Some(version));
        let OneOf::Left(edit) = &edits[0].edits[0] else {
            panic!("expected text edit")
        };
        assert_eq!(edit.new_text, format!(": {inferred_type}"));

        let inner_use = source.rfind("inner }").unwrap();
        let references = server
            .references_at(uri, byte_offset_to_lsp_position(source, inner_use), true)
            .await;
        assert_eq!(references.len(), 2, "{references:#?}");
        assert!(references.iter().all(|location| location.uri == *uri));
    }

    let before = source("2", "double");
    server
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "spar".into(),
                version: 1,
                text: before.clone(),
            },
        })
        .await;
    check(server, &uri, &before, 1, "int", "double", "measure").await;

    let after = source("\"two\"", "measure");
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: after.clone(),
            }],
        })
        .await;
    wait_for_document_version(server, &uri, 2).await;
    check(server, &uri, &after, 2, "string", "measure", "double").await;
    assert!(
        !uri.to_file_path().unwrap().exists(),
        "the document stayed unsaved"
    );
}

#[test]
fn task27_structured_pipe_type_errors_are_tagged_as_lsp_pipeline_diagnostics() {
    let source = r#"
function onlyInts(values: List<int>) -> int { return 1; };
var names: List<string> = [];
var count: int = names | onlyInts();
"#;
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let diagnostic = state
        .diagnostics()
        .into_iter()
        .find(|diagnostic| diagnostic.message.contains("structured pipe"))
        .unwrap_or_else(|| {
            panic!(
                "missing structured-pipe diagnostic: {:?}",
                state.diagnostics()
            )
        });
    assert_eq!(
        diagnostic.code,
        Some(NumberOrString::String("structured-pipe".to_string()))
    );
    assert!(
        diagnostic.message.contains("List<string>"),
        "{}",
        diagnostic.message
    );
    assert!(
        diagnostic.message.contains("List<int>"),
        "{}",
        diagnostic.message
    );
}

#[test]
fn structured_pipe_errors_from_imported_files_keep_their_origin_prefix() {
    let source = r#"
function onlyInts(values: List<int>) -> int { return 1; };
var names: List<string> = [];
var count: int = names | onlyInts();
"#;
    let mut state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let id = spar::source_map::register("/tmp/ls-pipe2.spar", "var x: int = 1;\n");
    // The same error, but as if it came from an imported file: its offsets
    // mean nothing in the open document, so the document must not be used to
    // rewrite its message.
    let mut found = false;
    for error in &mut state.errors {
        if error.base().to_string().contains("structured pipe") {
            error.span_mut().file = id;
            found = true;
        }
    }
    assert!(found, "{:?}", state.errors);
    let diagnostic = state
        .diagnostics()
        .into_iter()
        .find(|diagnostic| diagnostic.message.contains("structured pipe"))
        .expect("diagnostic");
    assert!(
        diagnostic.message.contains("/tmp/ls-pipe2.spar:"),
        "{}",
        diagnostic.message
    );
}

#[test]
fn task27_structured_pipe_operator_and_stage_receive_semantic_tokens() {
    let source = r#"
function countInts(values: List<int>) -> int { return 1; };
var values: List<int> = [];
var count: int = values | countInts();
"#;
    let tokens = rendered_tokens(source);
    assert!(
        tokens
            .iter()
            .any(|(text, token_type, _)| text == "|" && *token_type == TT_STRUCTURED_PIPE),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, token_type, _)| text == "countInts" && *token_type == TT_FUNCTION),
        "{tokens:?}"
    );
    assert_eq!(
        TOKEN_TYPES[TT_STRUCTURED_PIPE as usize],
        SemanticTokenType::new("structuredPipe")
    );
}

#[test]
fn closure_pipe_delimiters_are_not_value_pipe_semantic_tokens() {
    let source = "fn main() -> int { return 1 | |value: int| value + 1; };";
    let tokens = rendered_tokens(source);
    assert_eq!(
        tokens
            .iter()
            .filter(|(text, ty, _)| text == "|" && *ty == TT_STRUCTURED_PIPE)
            .count(),
        1,
        "{tokens:?}"
    );
}

#[test]
fn mixed_pipeline_semantic_tokens_cover_bridges_codecs_and_structured_stage() {
    let source = r#"
use pkg std::data::{ where };
function demo() -> __shell {
    return __shell {
        printf 'name,age\nObi,24\n'
            | from csv
            | where(predicate: |row: Record| row.age > 20)
            | to json;
    };
};
"#;
    let tokens = rendered_tokens(source);

    assert_eq!(
        tokens
            .iter()
            .filter(|(text, ty, _)| text == "from" && *ty == TT_KEYWORD)
            .count(),
        1,
        "expected mixed-pipeline `from` as a keyword: {tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "csv" && *ty == TT_SHELL_ARGUMENT),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .filter(|(text, ty, _)| text == "|" && *ty == TT_STRUCTURED_PIPE)
            .count()
            >= 2,
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "where" && *ty == TT_FUNCTION),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "row" && *ty == TT_PARAMETER),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "age" && *ty == TT_PROPERTY),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "to" && *ty == TT_KEYWORD),
        "{tokens:?}"
    );
    assert!(
        tokens
            .iter()
            .any(|(text, ty, _)| text == "json" && *ty == TT_SHELL_ARGUMENT),
        "{tokens:?}"
    );
}

#[test]
fn mixed_pipeline_semantic_ranges_survive_utf16_prefixes() {
    let source = r#"function demo() -> __shell { return __shell { printf '猫🙂\n' | from lines | to json; }; };"#;
    let tokens = rendered_tokens(source);
    for needle in ["from", "lines", "|", "to", "json"] {
        assert!(
            tokens.iter().any(|(text, _, _)| text == needle),
            "missing {needle}: {tokens:?}"
        );
    }
}

#[test]
fn task27_pipeline_generic_matcher_preserves_bound_container_types() {
    let expected = SparType::Applied {
        name: "Table".to_string(),
        arguments: vec![SparType::TypeParameter("T".to_string())],
    };
    let actual = SparType::Applied {
        name: "Table".to_string(),
        arguments: vec![SparType::Named("User".to_string())],
    };
    let mut bindings = HashMap::new();
    assert!(bind_pipeline_type_parameters(
        &expected,
        &actual,
        &mut bindings
    ));
    assert_eq!(
        substitute_pipeline_type(&expected, &bindings),
        actual,
        "the piped row type must flow through generic Table<T> stages"
    );
}

#[test]
fn task28_formatter_round_trips_impl_closure_and_structured_pipe_syntax() {
    let source = concat!(
        "struct User { name: string = \"Obi\"; };\n",
        "impl User { function label(self, prefix: string) -> string { return prefix + self.name; }; };\n",
        "var users: List<User> = [];\n",
        "var names: List<string> = users | map(transform: fn(user: User) -> string => user.name);\n",
    );

    let formatted = format_document_source(source).expect("Task 28 syntax must be formatter-safe");
    assert!(formatted.contains("impl User"), "{formatted}");
    // The canonical formatter normalizes the legacy `fn(...) => expr` closure
    // to the pipe-closure form (`|params| -> ret expr`, no `=>` for an
    // expression body) — this asserts the round trip lands there, not that
    // the legacy spelling survives verbatim.
    assert!(
        formatted.contains("transform: |user: User| -> string user.name"),
        "{formatted}"
    );
    assert!(formatted.contains("| map("), "{formatted}");
    assert_eq!(format_document_source(&formatted).unwrap(), formatted);
}

#[test]
fn task28_auto_import_uses_value_import_for_constructible_structs() {
    let temp = tempfile::tempdir().unwrap();
    let lib_path = temp.path().join("models.spar");
    let main_path = temp.path().join("main.spar");
    let lib_source = "export struct User { name: string = \"Obi\"; };\n";
    std::fs::write(&lib_path, lib_source).unwrap();
    std::fs::write(&main_path, "var user: User = User();\n").unwrap();

    let lib_uri = Url::from_file_path(&lib_path).unwrap();
    let main_uri = Url::from_file_path(&main_path).unwrap();
    let lib_state = SparLanguageServer::analyze_path(lib_source, &lib_path);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);

    let constructor_candidates = auto_import_candidates(&index, "User", &main_uri, false);
    let constructor = constructor_candidates
        .iter()
        .find(|candidate| candidate.name == "User")
        .expect("constructible struct should be auto-importable in value context");
    assert!(
        !constructor.type_only,
        "constructor use requires a normal import"
    );

    let type_candidates = auto_import_candidates(&index, "User", &main_uri, true);
    let type_candidate = type_candidates
        .iter()
        .find(|candidate| candidate.name == "User")
        .expect("struct should also be auto-importable in type context");
    assert!(
        !type_candidate.type_only,
        "Spar `import type` accepts type/enum only; structs must use a normal import"
    );
}

#[test]
fn triple_slash_doc_comments_are_stripped_correctly_and_plain_slash_slash_is_not_documentation() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source = concat!(
        "/// Adds two numbers together.\n",
        "function add(a: int, b: int) -> int { return a + b; };\n",
        "\n",
        "// Just an implementation note, not documentation.\n",
        "function helper() -> int { return 1; };\n",
    );
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let add = index.find_by_name("add").into_iter().next().expect("add");
    assert_eq!(
        add.documentation.as_deref(),
        Some("Adds two numbers together."),
        "a /// doc comment must be stripped down to its text, no stray leading '/'"
    );

    let helper = index
        .find_by_name("helper")
        .into_iter()
        .next()
        .expect("helper");
    assert_eq!(
        helper.documentation, None,
        "a plain // comment is an implementation note, not documentation"
    );
}

#[test]
fn task28_import_completion_and_resolve_expose_leading_documentation() {
    let temp = tempfile::tempdir().unwrap();
    let lib_path = temp.path().join("lib.spar");
    let source = concat!(
        "/// Build a friendly greeting for a user.\n",
        "export function greet(name: string) -> string { return \"hello \" + name; };\n",
        "\n",
        "/// Canonical user value used by callers.\n",
        "export struct User { name: string = \"Obi\"; };\n",
        "impl User {\n",
        "    /// Render the public user label.\n",
        "    function label(self) -> string { return self.name; };\n",
        "};\n",
    );
    std::fs::write(&lib_path, source).unwrap();

    let items =
        selective_import_completion_items(temp.path(), "lib.spar", false, false, &HashSet::new())
            .expect("import completion");
    let greet = items
        .iter()
        .find(|item| item.label == "greet")
        .expect("greet completion");
    let import_docs = match greet
        .documentation
        .as_ref()
        .expect("inline import documentation")
    {
        Documentation::String(value) => value.clone(),
        Documentation::MarkupContent(content) => content.value.clone(),
    };
    assert!(import_docs.contains("friendly greeting"), "{import_docs}");

    let uri = Url::from_file_path(&lib_path).unwrap();
    let state = SparLanguageServer::analyze_path(source, &lib_path);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let user = index
        .symbols_for_uri(&uri)
        .iter()
        .find(|symbol| symbol.kind == IndexedSymbolKind::Struct && symbol.name == "User")
        .expect("indexed struct");
    assert_eq!(
        user.documentation.as_deref(),
        Some("Canonical user value used by callers.")
    );
    let method = index
        .symbols_for_uri(&uri)
        .iter()
        .find(|symbol| symbol.semantic_path == "User::label")
        .expect("indexed method");
    assert_eq!(
        method.documentation.as_deref(),
        Some("Render the public user label.")
    );
    assert!(format_hover_indexed_method(method)
        .expect("method hover")
        .contains("Render the public user label."));

    let item = CompletionItem {
        label: "User".into(),
        data: Some(completion_data(user.id.0.clone(), "lib.spar")),
        ..CompletionItem::default()
    };
    let resolved = enrich_completion_from_index(item, &index, true, true);
    let resolved_docs = match resolved.documentation.expect("resolved documentation") {
        Documentation::String(value) => value,
        Documentation::MarkupContent(content) => content.value,
    };
    assert!(
        resolved_docs.contains("Canonical user value"),
        "{resolved_docs}"
    );
}

#[tokio::test]
async fn indexed_docs_reach_local_and_imported_hover() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    let library = "//! Library greeting utilities.\n/// Greets a caller.\nexport function greet(name: string) -> string { return name; };\n";
    let source = concat!(
        "use mod lib as lib;\n",
        "/// Returns a local value.\n",
        "function local() -> string { return \"x\"; };\n",
        "function main() -> string { local(); return lib::greet(name: \"Ada\"); };\n",
    );
    std::fs::write(&lib, library).unwrap();
    std::fs::write(&main, source).unwrap();
    let lib_uri = Url::from_file_path(&lib).unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();
    let lib_state = SparLanguageServer::analyze_path(library, &lib);
    let main_state = SparLanguageServer::analyze_path(source, &main);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);
    index.replace_document(&main_uri, &main_state);
    let (service, _socket) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::from([(main_uri.clone(), main_state)]))),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(index)),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    let module = hover_text(server, &main_uri, source, "return lib")
        .await
        .expect("module hover");
    assert!(module.contains("Library greeting utilities."), "{module}");
    let completion_offset = source.find("return lib::greet").unwrap() + "return ".len();
    let completion = server
        .completion_raw(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone(),
                },
                position: byte_offset_to_lsp_position(source, completion_offset),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        })
        .await
        .unwrap()
        .expect("completion");
    let CompletionResponse::Array(items) = completion else {
        panic!("expected completion array");
    };
    assert_eq!(
        items
            .iter()
            .find(|item| item.label == "lib")
            .unwrap()
            .documentation,
        Some(Documentation::String("Library greeting utilities.".into()))
    );
    let imported = hover_text(server, &main_uri, source, "return lib::greet")
        .await
        .expect("imported function hover");
    assert!(imported.contains("Greets a caller."), "{imported}");
    let local = hover_text(server, &main_uri, source, "function local")
        .await
        .expect("local function hover");
    assert!(local.contains("Returns a local value."), "{local}");
}

#[test]
fn indexed_docs_reach_completion_and_signature_help() {
    let temp = tempfile::tempdir().unwrap();
    let lib = temp.path().join("lib.spar");
    let main = temp.path().join("main.spar");
    let library = "//! Library greeting utilities.\n/// Greets a caller.\nexport function greet(name: string) -> string { return name; };\n";
    let source = concat!(
        "use mod lib as lib;\n",
        "/// Returns a local value.\n",
        "function local() -> string { return \"x\"; };\n",
        "function main() -> string { local(); return lib::greet(name: \"Ada\"); };\n",
    );
    std::fs::write(&lib, library).unwrap();
    std::fs::write(&main, source).unwrap();
    let lib_uri = Url::from_file_path(&lib).unwrap();
    let main_uri = Url::from_file_path(&main).unwrap();
    let lib_state = SparLanguageServer::analyze_path(library, &lib);
    let main_state = SparLanguageServer::analyze_path(source, &main);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&lib_uri, &lib_state);
    index.replace_document(&main_uri, &main_state);
    assert_eq!(
        index.module_doc_for_uri(&lib_uri),
        Some("Library greeting utilities.")
    );
    let symbols = main_state.effective_symbols().expect("compiled source");

    let mut local_items = function_completion_items(&symbols.functions, false);
    add_indexed_docs(&mut local_items, &index, &main_uri);
    assert_eq!(
        local_items
            .iter()
            .find(|item| item.label == "local")
            .unwrap()
            .documentation,
        Some(Documentation::String("Returns a local value.".into()))
    );
    let imported = main_state.effective_import_symbols().get("lib").unwrap();
    let mut imported_items = import_completion_items(imported);
    add_indexed_docs(&mut imported_items, &index, &lib_uri);
    assert_eq!(
        imported_items
            .iter()
            .find(|item| item.label == "greet")
            .unwrap()
            .documentation,
        Some(Documentation::String("Greets a caller.".into()))
    );

    let local_call = "local(";
    let local_help =
        signature_help_at(&main_state, &index, &main_uri, local_call, local_call.len())
            .expect("local signature");
    assert!(matches!(
        &local_help.signatures[0].documentation,
        Some(Documentation::String(doc)) if doc.contains("Returns a local value.")
    ));
    let imported_call = "lib::greet(name: ";
    let imported_help = signature_help_at(
        &main_state,
        &index,
        &main_uri,
        imported_call,
        imported_call.len(),
    )
    .expect("imported signature");
    assert!(matches!(
        &imported_help.signatures[0].documentation,
        Some(Documentation::String(doc)) if doc.contains("Greets a caller.")
    ));
}

#[test]
fn builtin_type_methods_and_record_dynamic_fields_are_completed() {
    let declarations = r#"
use pkg std::data::{ collectTable };
struct User { name: string = "Obi"; age: int = 24; };
"#;
    let analyzed = format!(
        "{declarations}\nfunction demo() -> void {{ var s: string = \"x\"; var xs: [int] = [1]; var r: Record = {{ a: 1; }}; var people: [User] = [User()]; var t: Table<User> = people |> collectTable(); s; xs; r; t; }};"
    );
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(&analyzed, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let labels_after = |receiver: &str| -> Vec<String> {
        let source = format!(
            "{declarations}\nfunction demo() -> void {{ var s: string = \"x\"; var xs: [int] = [1]; var r: Record = {{ a: 1; }}; var people: [User] = [User()]; var t: Table<User> = people |> collectTable(); {receiver}"
        );
        let offset = source.len();
        typed_member_items_indexed(
            &source,
            offset,
            state.effective_symbols().expect("symbols"),
            &index,
            &uri,
        )
        .expect("member access")
        .into_iter()
        .map(|item| item.label)
        .collect()
    };

    let text = labels_after("s.");
    assert!(text.contains(&"length".to_string()), "{text:?}");
    let list = labels_after("xs.");
    assert!(list.contains(&"length".to_string()), "{list:?}");
    let record = labels_after("r.");
    for expected in ["has", "keys", "asStr", "asInt", "asFloat", "asBool"] {
        assert!(record.contains(&expected.to_string()), "{record:?}");
    }
    // A field of a dynamic Record is dynamic too, so the bridge methods apply.
    let field = labels_after("r.a.");
    assert!(field.contains(&"asInt".to_string()), "{field:?}");
    let table = labels_after("t.");
    assert!(table.contains(&"filter".to_string()), "{table:?}");
    assert!(
        table.contains(&"name".to_string()) || table.contains(&"length".to_string()),
        "{table:?}"
    );
}

#[test]
fn call_result_receiver_completes_members_from_checker_types() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source = "struct Shelf { id: int; name: string; };\nimpl Shelf { fn label(self) -> string { return self.name; }; };\nfn make(id: int) -> Shelf { return Shelf(id: id, name: \"n\"); };\nfn main() -> int {\n    var s = make(id: 1).;\n    return 0;\n};\n";
    let offset = source.find("make(id: 1).").unwrap() + "make(id: 1).".len();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let items = typed_member_items_with_types(
        &state,
        offset,
        state.effective_symbols().expect("symbols"),
        &index,
        &uri,
    )
    .expect("member items");
    let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.contains(&"label") && labels.contains(&"name"),
        "{labels:?}"
    );
}

#[test]
fn namespaced_constructor_completes_inherited_trait_default_and_fields() {
    let dir = tempfile::tempdir().unwrap();
    let provider_path = dir.path().join("contract.spar");
    let main_path = dir.path().join("main.spar");
    let provider = "export trait Value { fn value(self) -> int { return 7; }; };\nexport struct Box { id: int = 3; };\nimpl Value for Box {};\n";
    let saved = "use mod contract as contract;\nfn main() -> int { return contract::Box().id; };\n";
    let source = "use mod contract as contract;\nfn main() -> int { return contract::Box().; };\n";
    std::fs::write(&provider_path, provider).unwrap();
    std::fs::write(&main_path, saved).unwrap();
    let uri = Url::from_file_path(&main_path).unwrap();
    let mut state = SparLanguageServer::analyze_path(saved, &main_path);
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    state.symbols = None;
    state.ast = None;
    state.source = source.to_string();
    // A stale local snapshot still has the current import's provider symbols.
    state.last_good_symbols = SparLanguageServer::analyze("", dir.path()).symbols;
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    let offset = source.find("contract::Box().").unwrap() + "contract::Box().".len();
    let items = typed_member_items_with_types(
        &state,
        offset,
        state.effective_symbols().unwrap(),
        &index,
        &uri,
    )
    .unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.label == "value" && item.detail.as_deref() == Some("value() -> int")),
        "{items:#?}"
    );
    assert!(
        items.iter().any(|item| item.label == "id"
            && item.kind == Some(CompletionItemKind::FIELD)
            && item.detail.as_deref() == Some("int")),
        "{items:#?}"
    );
}

#[test]
fn resolve_errors_do_not_disable_semantic_features() {
    let source = "struct Shelf { id: int; };\nfn total(shelf: Shelf) -> int { return shelf.id; };\nfn main() -> int {\n    var v = total();\n    return 0;\n};\n";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(
        state.effective_symbols().is_some(),
        "a resolve error must not discard every symbol"
    );
}

#[test]
fn mangled_import_names_never_reach_display_text() {
    assert_eq!(
        format_spar_type(&SparType::List(Box::new(SparType::Named(
            "SparModulec5a597130d9698afShelve".into()
        )))),
        "List<Shelve>"
    );
}

const WHILE_SOURCE: &str = concat!(
    "function main() -> int {\n",
    "    var mut count: int = 0;\n",
    "    while count < 3 {\n",
    "        var step: int = 2;\n",
    "        count = count + step;\n",
    "    }\n",
    "    loop {\n",
    "        var bump: int = 1;\n",
    "        count = count + bump;\n",
    "        if count > 9 { break; }\n",
    "    }\n",
    "    return count;\n",
    "};\n",
);

#[test]
fn definition_inside_while_and_loop_bodies_finds_locals() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(WHILE_SOURCE, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:?}", state.errors);
    // `step` used on line index 4, declared on line index 3 (inside the while body)
    let use_site = position_of(WHILE_SOURCE, "count + step", 8);
    let location = definition_at(&uri, &state, use_site).expect("definition of step");
    assert_eq!(location.range.start.line, 3, "{:?}", location.range);
    // `bump` inside the loop body
    let use_site = position_of(WHILE_SOURCE, "count + bump", 8);
    let location = definition_at(&uri, &state, use_site).expect("definition of bump");
    assert_eq!(location.range.start.line, 7, "{:?}", location.range);
    // `count` in the while condition resolves to the outer local
    let use_site = position_of(WHILE_SOURCE, "count < 3", 1);
    let location = definition_at(&uri, &state, use_site).expect("definition of count");
    assert_eq!(location.range.start.line, 1, "{:?}", location.range);
}

#[test]
fn completion_sees_locals_and_member_types_inside_while_and_loop_bodies() {
    for keyword in ["while count < 3", "loop"] {
        let names = local_name_list(&format!(
            "function f(p: string) -> int {{\n    var mut count: int = 0;\n    {keyword} {{\n        var inner: string = p;\n        |\n        count = count + 1;\n    }}\n    return count;\n}};\n"
        ));
        for expected in ["p", "count", "inner"] {
            assert!(
                names.contains(&expected.to_string()),
                "{keyword}: missing {expected}: {names:?}"
            );
        }
    }
    let source = "function f(p: string) -> int {\n    var mut n: int = 0;\n    while n < 3 {\n        var text: string = p;\n        text.|\n        n = n + 1;\n    }\n    return n;\n};\n";
    let state = SparLanguageServer::analyze(
        &source.replace("        text.|\n", "        text.length();\n"),
        std::path::Path::new("/workspace"),
    );
    let symbols = state.effective_symbols().expect("symbols").clone();
    let (marked_source, offset) = marked(source);
    let labels = typed_member_items(&marked_source, offset, &symbols)
        .map(|items| items.into_iter().map(|item| item.label).collect::<Vec<_>>())
        .expect("string members inside a while body");
    assert!(labels.iter().any(|l| l == "length"), "{labels:?}");
}

const CONST_SOURCE: &str = concat!(
    "export const MAX_TRIES: int = 3;\n",
    "function main() -> int {\n",
    "    const step: int = MAX_TRIES * 2;\n",
    "    var mut total: int = 0;\n",
    "    total = total + step + MAX_TRIES;\n",
    "    return total;\n",
    "};\n",
);

#[test]
fn definition_and_symbols_understand_const_declarations() {
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let state = SparLanguageServer::analyze(CONST_SOURCE, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:?}", state.errors);
    let location = definition_at(&uri, &state, position_of(CONST_SOURCE, "total + step", 8))
        .expect("definition of step");
    assert_eq!(location.range.start.line, 2, "{:?}", location.range);
    let location = definition_at(
        &uri,
        &state,
        position_of(CONST_SOURCE, "step + MAX_TRIES;", 9),
    )
    .expect("definition of MAX_TRIES");
    assert_eq!(location.range.start.line, 0, "{:?}", location.range);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);
    assert!(
        workspace_symbols(&index, "MAX_TRIES")
            .iter()
            .any(|s| s.name == "MAX_TRIES"),
        "top-level const must be a workspace symbol"
    );
}

#[test]
fn const_hover_shows_the_folded_value() {
    let state = SparLanguageServer::analyze(CONST_SOURCE, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("symbols");
    let entry = symbols.globals.get("MAX_TRIES").expect("global");
    let text = format_hover_global("MAX_TRIES", entry, symbols.constants.get("MAX_TRIES"));
    assert!(
        text.contains("(const) MAX_TRIES: export int = 3") || text.contains("(const) MAX_TRIES:"),
        "{text}"
    );
    assert!(text.contains("= 3"), "{text}");
}

#[test]
fn completion_offers_local_consts() {
    let names = local_name_list(concat!(
        "function f() -> int {\n",
        "    const step: int = 2;\n",
        "    |\n",
        "    return step;\n",
        "};\n",
    ));
    assert!(names.contains(&"step".to_string()), "{names:?}");
}

fn import_parity_dump(source_marked: &str, base: &std::path::Path) -> Vec<String> {
    let offset = source_marked.find('|').expect("cursor marker");
    let clean = source_marked.replacen('|', "", 1);
    let EditorContext::SelectiveImport {
        type_only,
        package,
        path,
        already,
        ..
    } = editor_context(&clean, None, offset)
    else {
        return vec!["<not selective import>".to_string()];
    };
    let Some(path) = path else {
        return vec!["<no path>".to_string()];
    };
    let Some(items) = selective_import_completion_items(base, &path, package, type_only, &already)
    else {
        return vec!["<none>".to_string()];
    };
    items
        .iter()
        .map(|item| {
            let docs = item.documentation.as_ref().map(|d| match d {
                Documentation::String(v) => v.clone(),
                Documentation::MarkupContent(c) => c.value.clone(),
            });
            let id = item
                .data
                .as_ref()
                .and_then(|d| d.get("symbolId"))
                .and_then(|v| v.as_str());
            let origin = item
                .data
                .as_ref()
                .and_then(|d| d.get("origin"))
                .and_then(|v| v.as_str());
            format!(
                "{}|{:?}|{:?}|{:?}|{:?}|{:?}",
                item.label,
                item.kind,
                item.detail,
                docs,
                item.filter_text,
                (
                    id.map(|s| s.replace(base.to_string_lossy().as_ref(), "<TMP>")),
                    origin
                )
            )
        })
        .collect()
}

// Expected values recorded from the pre-refactor implementation.
fn parity_all() -> Vec<&'static str> {
    vec![
        "Mode|Some(Enum)|Some(\"enum\")|None|Some(\"Mode\")|(Some(\"file://<TMP>/lib.spar#enum:Mode:238:242\"), Some(\"lib\"))",
        "Tools|Some(Module)|Some(\"function group\")|None|Some(\"Tools\")|(Some(\"file://<TMP>/lib.spar#function-group:Tools:264:277\"), Some(\"lib\"))",
        "User|Some(Struct)|Some(\"struct\")|None|Some(\"User\")|(Some(\"file://<TMP>/lib.spar#struct:User:200:206\"), Some(\"lib\"))",
        "count|Some(Variable)|Some(\"int\")|Some(\"A counter.\")|Some(\"count\")|(Some(\"file://<TMP>/lib.spar#variable:count:173:176\"), Some(\"lib\"))",
        "greet|Some(Function)|Some(\"greet(name: string, loud: bool = false) -> string\")|Some(\"Greets a user.\")|Some(\"greet\")|(Some(\"file://<TMP>/lib.spar#function:greet:35:40\"), Some(\"lib\"))",
    ]
}

fn parity_without_count() -> Vec<&'static str> {
    vec![
        "Mode|Some(Enum)|Some(\"enum\")|None|Some(\"Mode\")|(Some(\"file://<TMP>/lib.spar#enum:Mode:238:242\"), Some(\"lib\"))",
        "Tools|Some(Module)|Some(\"function group\")|None|Some(\"Tools\")|(Some(\"file://<TMP>/lib.spar#function-group:Tools:264:277\"), Some(\"lib\"))",
        "User|Some(Struct)|Some(\"struct\")|None|Some(\"User\")|(Some(\"file://<TMP>/lib.spar#struct:User:200:206\"), Some(\"lib\"))",
        "greet|Some(Function)|Some(\"greet(name: string, loud: bool = false) -> string\")|Some(\"Greets a user.\")|Some(\"greet\")|(Some(\"file://<TMP>/lib.spar#function:greet:35:40\"), Some(\"lib\"))",
    ]
}

fn parity_without_user() -> Vec<&'static str> {
    vec![
        "Mode|Some(Enum)|Some(\"enum\")|None|Some(\"Mode\")|(Some(\"file://<TMP>/lib.spar#enum:Mode:238:242\"), Some(\"lib\"))",
        "Tools|Some(Module)|Some(\"function group\")|None|Some(\"Tools\")|(Some(\"file://<TMP>/lib.spar#function-group:Tools:264:277\"), Some(\"lib\"))",
        "count|Some(Variable)|Some(\"int\")|Some(\"A counter.\")|Some(\"count\")|(Some(\"file://<TMP>/lib.spar#variable:count:173:176\"), Some(\"lib\"))",
        "greet|Some(Function)|Some(\"greet(name: string, loud: bool = false) -> string\")|Some(\"Greets a user.\")|Some(\"greet\")|(Some(\"file://<TMP>/lib.spar#function:greet:35:40\"), Some(\"lib\"))",
    ]
}

#[test]
fn import_completion_output_matches_recorded_pre_refactor_values() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("lib.spar"),
        concat!(
            "/// Greets a user.\n",
            "export function greet(name: string, loud: bool = false) -> string { return name; };\n",
            "private function secret() -> int { return 0; };\n",
            "/// A counter.\n",
            "export var count: int = 1;\n",
            "export struct User { name: string; };\n",
            "export enum Mode { Fast, Safe };\n",
            "functionGroup Tools { function run(input: string) -> int { return 0; } };\n",
            "var hidden: int = 2;\n",
        ),
    )
    .unwrap();
    let dump = |src: &str| import_parity_dump(src, temp.path());
    assert_eq!(dump("use mod lib::{ | };"), parity_all());
    assert_eq!(dump("use mod lib::{gr| };"), parity_all());
    assert_eq!(dump("use mod lib::{count, | };"), parity_without_count());
    assert_eq!(dump("use mod lib::{count, us| };"), parity_without_count());
    // The word under the cursor counts as already listed.
    assert_eq!(dump("use mod lib::{User| };"), parity_without_user());

    // Stdlib spans, paths and the exact export count move with the stdlib, so
    // pin only labels, kinds and details of a few well-known names.
    let package = dump("use pkg std::fs::{ | };");
    assert!(package.len() >= 10, "{}", package.len());
    let field = |label: &str, index: usize| {
        package
            .iter()
            .find(|line| line.split('|').next() == Some(label))
            .map(|line| line.split('|').nth(index).unwrap().to_string())
    };
    assert_eq!(field("FileMetadata", 1).as_deref(), Some("Some(Struct)"));
    assert_eq!(
        field("FileMetadata", 2).as_deref(),
        Some("Some(\"struct\")")
    );
    assert_eq!(field("readText", 1).as_deref(), Some("Some(Function)"));
    assert_eq!(
        field("readText", 2).as_deref(),
        Some("Some(\"readText(path: string) -> string\")")
    );
    assert_eq!(
        field("createDir", 2).as_deref(),
        Some("Some(\"createDir(path: string, recursive: bool) -> void\")")
    );
}

#[test]
fn import_completion_for_failing_library_lists_names_without_details() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("lib.spar"),
        concat!(
            "export var transform: fn(value: int) -> int = |value: int| value + 1;\n",
            "export function broken() -> int { return \"no\"; };\n",
        ),
    )
    .unwrap();
    let lines = import_parity_dump("use mod lib::{ | };", temp.path());
    let broken = lines
        .iter()
        .find(|l| l.starts_with("broken|"))
        .expect("broken listed");
    assert!(broken.contains("Some(Function)"), "{broken}");
    assert!(
        broken.contains("#function:broken:"),
        "declaration span used: {broken}"
    );
    let transform = lines
        .iter()
        .find(|l| l.starts_with("transform|"))
        .expect("transform listed");
    assert!(transform.contains("Some(Function)"), "{transform}");
    assert!(transform.contains("#callable:transform:"), "{transform}");
}

#[test]
fn import_adapter_derives_path_and_package_from_the_cursor() {
    match context_from_marked("use pkg std::fs::{ | };") {
        EditorContext::SelectiveImport { package, path, .. } => {
            assert!(package);
            assert_eq!(path.as_deref(), Some("std/fs"));
        }
        other => panic!("{other:?}"),
    }
    match context_from_marked("use pkg std::fs::{ | ") {
        EditorContext::SelectiveImport { package, path, .. } => {
            assert!(package);
            assert_eq!(path.as_deref(), Some("std/fs"));
        }
        other => panic!("{other:?}"),
    }
    match context_from_marked("use mod lib::{ | };") {
        EditorContext::SelectiveImport { package, path, .. } => {
            assert!(!package);
            assert_eq!(path.as_deref(), Some("lib"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        context_from_marked("import foo { | }"),
        EditorContext::Expression
    );
}

#[test]
fn import_completion_callable_variable_keeps_callable_symbol_id() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("lib.spar"),
        "export var transform: fn(value: int) -> int = |value: int| value + 1;\n",
    )
    .unwrap();
    assert_eq!(
        import_parity_dump("use mod lib::{ | };", temp.path()),
        vec![
            "transform|Some(Function)|Some(\"fn(value: int) -> int\")|None|Some(\"transform\")|(Some(\"file://<TMP>/lib.spar#callable:transform:7:10\"), Some(\"lib\"))"
        ]
    );
}

#[test]
fn import_context_adapter_keeps_editor_semantics() {
    // Alias position: the name before `as` and the cursor segment are listed.
    match context_from_marked("use mod lib::{a as | };") {
        EditorContext::SelectiveImport { already, .. } => {
            assert!(already.contains("a"), "{already:?}");
        }
        other => panic!("{other:?}"),
    }
    // The word under the cursor counts as listed.
    match context_from_marked("use mod lib::{cou|, other };") {
        EditorContext::SelectiveImport { already, .. } => {
            assert!(
                already.contains("cou") && already.contains("other"),
                "{already:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    // Before `{` the module path is completed; after `}` no identifiers are offered.
    assert!(matches!(
        context_from_marked("use mod li|b::{a};"),
        EditorContext::ImportPath { .. }
    ));
    assert_eq!(
        context_from_marked("use mod lib::{a} |;"),
        EditorContext::Expression
    );
    assert!(matches!(
        context_from_marked("use mod lib::{ a| };"),
        EditorContext::SelectiveImport { .. }
    ));
}

#[test]
fn intel_items_map_to_the_exact_completion_item_shape() {
    use spar::intel::{IntelItem, IntelKind};
    let item =
        |label: &str, kind, detail: Option<&str>, insert: &str, sort: Option<&str>| IntelItem {
            label: label.into(),
            kind,
            detail: detail.map(Into::into),
            insert_text: insert.into(),
            doc: None,
            sort_text: sort.map(Into::into),
        };
    // A field: no insert override, no format.
    let field = completion_item_from_intel(item(
        "name",
        IntelKind::Field,
        Some("string"),
        "",
        Some("000"),
    ));
    assert_eq!(
        (
            field.label.as_str(),
            field.kind,
            field.detail.as_deref(),
            field.insert_text.as_deref(),
            field.insert_text_format,
            field.sort_text.as_deref()
        ),
        (
            "name",
            Some(CompletionItemKind::FIELD),
            Some("string"),
            None,
            None,
            Some("000")
        )
    );
    // A builtin method: plain-text insert.
    let method = completion_item_from_intel(item(
        "append",
        IntelKind::Method,
        Some("append(value: int) -> void"),
        "append",
        Some("1_001_append"),
    ));
    assert_eq!(
        (
            method.kind,
            method.detail.as_deref(),
            method.insert_text.as_deref(),
            method.insert_text_format,
            method.sort_text.as_deref()
        ),
        (
            Some(CompletionItemKind::METHOD),
            Some("append(value: int) -> void"),
            Some("append"),
            Some(InsertTextFormat::PLAIN_TEXT),
            Some("1_001_append")
        )
    );
    // An enum member: label only.
    let member = completion_item_from_intel(item("Red", IntelKind::EnumMember, None, "", None));
    assert_eq!(
        (
            member.kind,
            member.detail,
            member.insert_text,
            member.insert_text_format,
            member.sort_text
        ),
        (
            Some(CompletionItemKind::ENUM_MEMBER),
            None,
            None,
            None,
            None
        )
    );
    // A Record's bridge method comes from the builtin method table.
    let uri = Url::parse("file:///workspace/main.spar").unwrap();
    let source =
        "fn main() -> int {\n    var r: Record = {};\n    var x = r.;\n    return 0;\n};\n";
    let offset = source.find("r.;").unwrap() + 2;
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let index = WorkspaceIndex::default();
    let items = typed_member_items_with_types(
        &state,
        offset,
        state.effective_symbols().expect("symbols"),
        &index,
        &uri,
    )
    .expect("record members");
    let as_str = items.iter().find(|i| i.label == "asStr").expect("asStr");
    assert_eq!(
        (
            as_str.kind,
            as_str.detail.as_deref(),
            as_str.insert_text.as_deref(),
            as_str.insert_text_format,
            as_str.sort_text.as_deref()
        ),
        (
            Some(CompletionItemKind::METHOD),
            Some("asStr() -> string"),
            Some("asStr"),
            Some(InsertTextFormat::PLAIN_TEXT),
            Some("1_000_asStr")
        )
    );
}
