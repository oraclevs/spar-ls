// ── Document state ────────────────────────────────────────────────────────────

struct DocumentState {
    source: String,
    version: Option<i32>,
    ast: Option<Program>,
    attributes: Option<spar::attributes::AttributeRegistry>,
    symbols: Option<SymbolTable>,
    import_symbols: HashMap<String, SymbolTable>,
    /// Resolved source path for namespace/aliased imports, keyed by the
    /// effective alias used in source. This is compiler-resolved so package
    /// imports and extensionless local imports work in navigation.
    import_paths: HashMap<String, PathBuf>,
    /// The file's own `Selective`/`TypeSelective` import
    /// declarations, from a fresh (pre-splice) parse of `source` — the
    /// compiled `ast` no longer has these as distinct items, since
    /// `expand_imports` splices their targets' items directly into it.
    /// Lets `definition_at`/references redirect a spliced-in symbol to its
    /// true origin file instead of trusting the local (possibly retagged)
    /// span baked into `ast`/`symbols`.
    spliced_import_decls: Vec<spar::ast::ImportDecl>,
    /// One resolved `SymbolTable` per `spliced_import_decls` entry, keyed
    /// by that import's raw path string — the same shape `import_symbols`
    /// uses for `Aliased` imports, computed the same way.
    spliced_import_symbols: HashMap<String, SymbolTable>,
    /// Resolved source path for each selective import, keyed by the raw
    /// import path string. Package imports and extensionless local imports
    /// cannot be reconstructed reliably with `base_dir.join(...)`, so
    /// definition/references use this compiler-resolved path instead.
    spliced_import_paths: HashMap<String, PathBuf>,
    #[allow(dead_code)]
    result: Option<EvalResult>,
    errors: Vec<SparError>,
    warnings: Vec<spar::naming::NamingWarning>,
    lints: Vec<spar::lints::LintDiagnostic>,
    last_good_symbols: Option<SymbolTable>,
    last_good_import_symbols: HashMap<String, SymbolTable>,
    /// Symbols of this file with its unparsable statements blanked out;
    /// only computed when the file itself does not compile. Keeps completion,
    /// hover and signatures working in a file with a broken line.
    repaired_symbols: Option<SymbolTable>,
}

impl DocumentState {
    fn diagnostics(&self) -> Vec<Diagnostic> {
        self.errors
            .iter()
            .filter(|error| !self.lints.iter().any(|lint| {
                lint.is_error()
                    && diagnostics::error_span(error) == &lint.span
                    && diagnostics::error_message(error).starts_with(lint.code)
            }))
            .map(|error| {
                let mut diagnostic = spar_error_to_diagnostic(error);
                if diagnostics::error_span(error).file == 0
                    && matches!(error.base(), SparError::ParseError { .. })
                    && diagnostics::error_message(error).starts_with("expected a name, found")
                {
                    let start = diagnostics::error_span(error).start.min(self.source.len());
                    let before = self.source[..start].trim_end();
                    if before.ends_with('.') && !before.ends_with("..") {
                        let dot = before.len() - 1;
                        diagnostic.range = Range {
                            start: byte_offset_to_lsp_position(&self.source, dot),
                            end: byte_offset_to_lsp_position(&self.source, dot + 1),
                        };
                        diagnostic.message = "incomplete member access: expected a name after '.'".into();
                    }
                }
                if diagnostic.code == Some(NumberOrString::String("structured-pipe".to_string())) {
                    if let Some(message) = structured_pipe_contextual_diagnostic(self, error) {
                        diagnostic.message = message;
                    }
                }
                diagnostic
            })
            .chain(self.warnings.iter().map(naming_warning_to_diagnostic))
            .chain(self.lints.iter().map(|lint| diagnostics::lint_to_diagnostic(lint, &self.source)))
            .collect()
    }

    fn effective_symbols(&self) -> Option<&SymbolTable> {
        self.symbols
            .as_ref()
            .or(self.repaired_symbols.as_ref())
            .or(self.last_good_symbols.as_ref())
    }

    #[cfg(test)]
    fn semantic_snapshot(&self) -> Option<spar::SemanticSnapshot> {
        self.effective_symbols()
            .cloned()
            .map(spar::SemanticSnapshot::new)
    }

    fn effective_import_symbols(&self) -> &HashMap<String, SymbolTable> {
        if !self.import_symbols.is_empty() {
            &self.import_symbols
        } else {
            &self.last_good_import_symbols
        }
    }
}
