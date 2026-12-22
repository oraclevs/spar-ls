fn run_code_lenses(state: &DocumentState, uri: &Url) -> Vec<CodeLens> {
    if uri.to_file_path().is_err() {
        return Vec::new();
    }
    // Parse this document directly: the compiled program may contain imported
    // declarations whose source spans belong to another file.
    let Some(mut program) = Lexer::new(&state.source)
        .tokenize()
        .ok()
        .and_then(|tokens| Parser::new(tokens).parse().ok())
    else {
        return Vec::new();
    };
    if spar::attributes::filter_cfg(&mut program, None).is_err() {
        return Vec::new();
    }
    let Some(main) = program.items.iter().find_map(|item| match item {
        TopLevelItem::Function(function) if function.name == "main" => Some(function),
        _ => None,
    }) else {
        return Vec::new();
    };
    if main.is_private || spar::compiler::validate_entry_signature(&program).is_err() {
        return Vec::new();
    }
    let range = Range::new(
        byte_offset_to_lsp_position(&state.source, main.name_span.start),
        byte_offset_to_lsp_position(&state.source, main.name_span.end),
    );
    vec![CodeLens {
        range,
        command: Some(Command {
            title: "Run".to_string(),
            command: "spar.execFile".to_string(),
            arguments: Some(vec![serde_json::Value::String(uri.to_string())]),
        }),
        data: None,
    }]
}

#[cfg(test)]
mod code_lens_cfg_tests {
    use super::*;

    #[test]
    fn run_lens_respects_cfg_filtered_main() {
        let source = "#[cfg(os: OsTypes::Android)] export fn main() -> int { return 0; };";
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let uri = Url::parse("file:///workspace/entry.spar").unwrap();
        assert_eq!(
            !run_code_lenses(&state, &uri).is_empty(),
            std::env::consts::OS == "android"
        );
    }
}
