use super::*;

fn position(source: &str, byte: usize) -> Position {
    byte_offset_to_lsp_position(source, byte)
}

fn token_at<'a>(source: &str, tokens: &'a [RawToken], byte: usize) -> Option<&'a RawToken> {
    let pos = position(source, byte);
    tokens
        .iter()
        .find(|token| token.line == pos.line && token.start_char == pos.character)
}

#[tokio::test]
async fn match_guard_binding_hover_definition_references_and_tokens_are_arm_local() {
    let source = r#"
enum Event { Count(value: int), Reset };
fn read(event: Event) -> int {
    return match event {
        Event::Count(value) if value > 5 => value,
        Event::Count(value) => value + 1,
        Event::Reset => 0,
    };
};
"#;
    let uri = Url::parse("file:///workspace/match.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let mut index = WorkspaceIndex::default();
    index.replace_document(&uri, &state);

    let first_decl = source.find("Count(value)").unwrap() + "Count(".len();
    let guard_use = source.find("value > 5").unwrap();
    let first_body_use = source.find("=> value,").unwrap() + "=> ".len();
    let second_decl = source.rfind("Count(value)").unwrap() + "Count(".len();
    let second_body_use = source.find("=> value + 1").unwrap() + "=> ".len();

    for byte in [guard_use, first_body_use] {
        let definition = definition_at(&uri, &state, position(source, byte)).unwrap();
        assert_eq!(definition.range.start, position(source, first_decl));
    }
    let second_definition = definition_at(&uri, &state, position(source, second_body_use)).unwrap();
    assert_eq!(second_definition.range.start, position(source, second_decl));
    let hover = local_binding_hover_at(&state, position(source, guard_use)).unwrap();
    assert!(hover.contains("(local binding) value: int"), "{hover}");

    let target = semantic_target_at(&uri, &state, position(source, guard_use), &index).unwrap();
    let occurrences = semantic_occurrences_in_document(&uri, &state, &target, &index);
    assert_eq!(occurrences.len(), 3, "{occurrences:#?}");
    assert!(occurrences
        .iter()
        .all(|entry| entry.range.start != position(source, second_decl)));

    let tokens = build_semantic_raw_tokens(&state);
    let declaration = token_at(source, &tokens, first_decl).unwrap();
    assert_eq!(declaration.token_type, TT_VARIABLE);
    assert_eq!(declaration.modifiers & MOD_DECLARATION, MOD_DECLARATION);
    let guard = token_at(source, &tokens, guard_use).unwrap();
    assert_eq!(guard.token_type, TT_VARIABLE);
    assert_eq!(guard.modifiers & MOD_DECLARATION, 0);
    let event_variant = source.find("Event::Count(value)").unwrap() + "Event::".len();
    assert_eq!(
        token_at(source, &tokens, event_variant).unwrap().token_type,
        TT_ENUM
    );

    let (service, _) = LspService::new(|client| SparLanguageServer {
        client,
        documents: Arc::new(Mutex::new(HashMap::new())),
        pending_versions: Arc::new(Mutex::new(HashMap::new())),
        importers: Arc::new(Mutex::new(HashMap::new())),
        workspace_root: Arc::new(Mutex::new(None)),
        workspace_index: Arc::new(Mutex::new(WorkspaceIndex::default())),
        client_features: Arc::new(Mutex::new(ClientFeatureSupport::default())),
    });
    let server = service.inner();
    *server.workspace_index.lock().await = index;
    server.documents.lock().await.insert(uri.clone(), state);
    let references = server
        .references_at(&uri, position(source, guard_use), true)
        .await;
    assert_eq!(references.len(), 3, "{references:#?}");
}

#[test]
fn struct_option_and_union_patterns_expose_bindings_and_tokens() {
    let source = r#"
struct Pair { left: int; right: int; };
fn difference(pair: Pair) -> int {
    return match pair {
        Pair { left, right: other } if left > other => left - other,
        _ => 0,
    };
};
fn optional(value: Option<int>) -> int {
    return match value { Some(item) if item > 0 => item, Some(other) => other, None => 0 };
};
fn unionValue(choice: int | string) -> int {
    return match choice { int(number) if number > 0 => number, int(other) => other, string(text) => text.length() };
};
"#;
    let uri = Url::parse("file:///workspace/patterns.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
    let alias_decl = source.find("right: other").unwrap() + "right: ".len();
    let alias_use = source.find("left > other").unwrap() + "left > ".len();
    assert_eq!(
        definition_at(&uri, &state, position(source, alias_use))
            .unwrap()
            .range
            .start,
        position(source, alias_decl)
    );
    let hover = local_binding_hover_at(&state, position(source, alias_use)).unwrap();
    assert!(hover.contains("other: int"), "{hover}");

    let tokens = build_semantic_raw_tokens(&state);
    let property = source.find("right: other").unwrap();
    assert_eq!(
        token_at(source, &tokens, property).unwrap().token_type,
        TT_PROPERTY
    );
    let alias = token_at(source, &tokens, alias_decl).unwrap();
    assert_eq!(alias.token_type, TT_VARIABLE);
    assert_eq!(alias.modifiers & MOD_DECLARATION, MOD_DECLARATION);
    for text in ["Some(item)", "None =>", "int(number)", "string(text)"] {
        let byte = source.find(text).unwrap();
        let expected = if text.starts_with("Some") || text.starts_with("None") {
            TT_ENUM
        } else {
            TT_TYPE
        };
        assert_eq!(
            token_at(source, &tokens, byte).unwrap().token_type,
            expected,
            "{text}"
        );
    }
    for text in ["item) if", "number) if", "text) =>"] {
        let byte = source.find(text).unwrap();
        let token = token_at(source, &tokens, byte).unwrap();
        assert_eq!(token.token_type, TT_VARIABLE);
        assert_eq!(token.modifiers & MOD_DECLARATION, MOD_DECLARATION);
    }
}
