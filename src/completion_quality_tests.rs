use super::*;

#[test]
fn named_enum_value_completion_uses_qualified_variants_and_matching_locals() {
    let source = "enum PastePolicy { ConfirmMultiline, NeverConfirm }; var defaultPolicy: PastePolicy = PastePolicy::NeverConfirm; fn choose(policy: PastePolicy) -> PastePolicy { var localPolicy: PastePolicy = policy; return localPolicy; };";
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().expect("resolved enum");
    let local_source = "fn choose(policy: PastePolicy) -> PastePolicy { var localPolicy: PastePolicy = policy; return localPolicy; };";
    let locals = local_names_at(
        local_source,
        local_source.find("return localPolicy").unwrap(),
    );
    let items = expected_argument_value_items("PastePolicy", symbols, &locals, true).unwrap();
    let labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(
        labels.contains(&"PastePolicy::ConfirmMultiline"),
        "{labels:?}"
    );
    assert!(labels.contains(&"PastePolicy::NeverConfirm"), "{labels:?}");
    assert!(labels.contains(&"localPolicy"), "{labels:?}");
    assert!(labels.contains(&"defaultPolicy"), "{labels:?}");
    assert!(!labels.contains(&"return"), "{labels:?}");
    assert_eq!(
        items
            .iter()
            .find(|item| item.label == "PastePolicy::NeverConfirm")
            .unwrap()
            .filter_text
            .as_deref(),
        Some("NeverConfirm")
    );
}

#[test]
fn named_bool_value_completion_only_offers_bool_values() {
    let state =
        SparLanguageServer::analyze("fn main() -> void {};", std::path::Path::new("/workspace"));
    let symbols = state.effective_symbols().unwrap();
    let items = expected_argument_value_items("bool", symbols, &[], true).unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        vec!["true", "false"]
    );
    assert!(expected_argument_value_items("string", symbols, &[], true).is_none());
}

#[test]
fn payload_variant_completion_inserts_named_fields() {
    let state = SparLanguageServer::analyze(
        "enum Rule { File(name: string), Always }; fn main() -> void {};",
        std::path::Path::new("/workspace"),
    );
    let symbols = state.effective_symbols().unwrap();
    let items = expected_argument_value_items("Rule", symbols, &[], true).unwrap();
    let file = items
        .iter()
        .find(|item| item.label == "Rule::File")
        .unwrap();
    assert_eq!(file.insert_text.as_deref(), Some("Rule::File(name: $1)"));
    assert_eq!(file.insert_text_format, Some(InsertTextFormat::SNIPPET));
    let plain = expected_argument_value_items("Rule", symbols, &[], false).unwrap();
    let file = plain
        .iter()
        .find(|item| item.label == "Rule::File")
        .unwrap();
    assert_eq!(file.insert_text.as_deref(), Some("Rule::File"));
    assert_eq!(file.insert_text_format, None);
}

#[tokio::test]
async fn named_argument_values_do_not_show_unrelated_expressions() {
    let source = "enum PastePolicy { ConfirmMultiline, NeverConfirm }; struct Settings { pastePolicy: PastePolicy; enabled: bool; }; fn configure() -> Settings { return Settings(pastePolicy: PastePolicy::NeverConfirm, enabled: true); };";
    let uri = Url::parse("file:///workspace/config.spar").unwrap();
    let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
    assert!(state.errors.is_empty(), "{:#?}", state.errors);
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
        .workspace_index
        .lock()
        .await
        .replace_document(&uri, &state);
    server.documents.lock().await.insert(uri.clone(), state);
    for (marker, expected) in [
        (
            "pastePolicy: ",
            vec!["PastePolicy::ConfirmMultiline", "PastePolicy::NeverConfirm"],
        ),
        ("enabled: ", vec!["true", "false"]),
    ] {
        let offset = source.rfind(marker).unwrap() + marker.len();
        let response = server
            .completion_raw(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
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
        for label in expected {
            assert!(labels.contains(&label), "{marker}: {labels:?}");
        }
        assert!(!labels.contains(&"return"), "{marker}: {labels:?}");
        assert!(!labels.contains(&"Settings"), "{marker}: {labels:?}");
    }

    let incomplete = source.replace("PastePolicy::NeverConfirm, enabled", ", enabled");
    let state = SparLanguageServer::analyze(&incomplete, std::path::Path::new("/workspace"));
    assert!(state.effective_symbols().is_some(), "{:#?}", state.errors);
    server.documents.lock().await.insert(uri.clone(), state);
    let offset = incomplete.rfind("pastePolicy: ").unwrap() + "pastePolicy: ".len();
    let response = server
        .completion_raw(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: byte_offset_to_lsp_position(&incomplete, offset),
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
    assert!(
        items
            .iter()
            .any(|item| item.label == "PastePolicy::NeverConfirm"),
        "{items:#?}"
    );
    assert!(
        !items.iter().any(|item| item.label == "return"),
        "{items:#?}"
    );
}
