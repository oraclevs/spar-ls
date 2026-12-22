// ── LSP Server ────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct SparLanguageServer {
    client: Client,
    documents: Arc<Mutex<HashMap<Url, DocumentState>>>,
    pending_versions: Arc<Mutex<HashMap<Url, i32>>>,
    importers: Arc<Mutex<HashMap<PathBuf, HashSet<PathBuf>>>>,
    workspace_root: Arc<Mutex<Option<PathBuf>>>,
    workspace_index: Arc<Mutex<WorkspaceIndex>>,
    client_features: Arc<Mutex<ClientFeatureSupport>>,
}

fn blank_function_around(text: &str, start: usize) -> String {
    let masked = masked_code(text);
    let bytes = masked.as_bytes();
    let Some(open) = bytes.get(start..).and_then(|tail| tail.iter().position(|b| *b == b'{'))
        .map(|at| start + at) else {
        return text.to_string();
    };
    let mut depth = 0usize;
    let mut end = None;
    for (at, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(at + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(mut end) = end else { return text.to_string() };
    if bytes.get(end) == Some(&b';') {
        end += 1;
    }
    let mut out = String::with_capacity(text.len());
    for (at, ch) in text.char_indices() {
        if (start..end).contains(&at) && ch != '\n' {
            out.extend(std::iter::repeat_n(' ', ch.len_utf8()));
        } else {
            out.push(ch);
        }
    }
    out
}

fn workspace_spar_files(root: &std::path::Path) -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !matches!(entry.file_name().to_str(), Some(".git" | ".worktrees" | ".spar" | "target" | "node_modules" | "dist" | "build" | ".next" | "vendor")) {
                    walk(&path, out);
                }
            } else if kind.is_file() && path.extension().and_then(|e| e.to_str()) == Some("spar") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    files
}

fn compile_import_symbols(
    jobs: Vec<(String, String, CompileOptions)>,
) -> HashMap<String, SymbolTable> {
    let mut symbols = HashMap::new();
    let mut jobs = jobs.into_iter();
    while let Some(first) = jobs.next() {
        let batch = std::iter::once(first).chain(jobs.by_ref().take(3));
        std::thread::scope(|scope| {
            let handles = batch
                .map(|(name, source, options)| {
                    scope.spawn(move || (name, Compiler::new(options).compile(&source).symbols))
                })
                .collect::<Vec<_>>();
            for handle in handles {
                let (name, imported) = handle.join().expect("import analysis thread panicked");
                if let Some(imported) = imported {
                    symbols.insert(name, imported);
                }
            }
        });
    }
    symbols
}

#[cfg(test)]
mod editor_evaluation_tests {
    use super::*;

    #[test]
    fn document_analysis_never_evaluates_source() {
        let root = tempfile::tempdir().unwrap();
        assert!(!SparLanguageServer::compile_options(root.path()).evaluate);
        assert!(
            !SparLanguageServer::compile_options_for_path(&root.path().join("main.spar")).evaluate
        );
        let state =
            SparLanguageServer::analyze("var sparOutput: Record = { answer: 42; };", root.path());
        assert!(state.errors.is_empty(), "{:#?}", state.errors);
        assert!(state.result.is_none());
    }

    #[test]
    fn workspace_scan_ignores_generated_and_dependency_directories() {
        let root = tempfile::tempdir().unwrap();
        for name in ["src", "target", "node_modules", "vendor", ".worktrees", ".next"] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("module.spar"), "var x = 1;").unwrap();
        }
        let files = workspace_spar_files(root.path());
        assert_eq!(files, vec![root.path().join("src/module.spar")]);
    }

    #[test]
    fn parallel_import_analysis_uses_current_overlays() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a.spar");
        let b = root.path().join("b.spar");
        std::fs::write(&a, "export fn alpha() -> int { return 1; };").unwrap();
        std::fs::write(&b, "export fn beta() -> int { return 2; };").unwrap();
        let source = "use mod a::{ alpha }; use mod b::{ beta }; var total: int = alpha() + beta();";
        let main = root.path().join("main.spar");
        let state = SparLanguageServer::analyze_path(source, &main);
        assert!(state.errors.is_empty(), "{:?}", state.errors);
        assert!(state.spliced_import_symbols["a"].functions.contains_key("alpha"));
        assert!(state.spliced_import_symbols["b"].functions.contains_key("beta"));

        let mut overlays = HashMap::new();
        overlays.insert(
            a.canonicalize().unwrap(),
            "export fn alpha() -> int { return 1; }; export fn gamma() -> int { return 3; };".to_string(),
        );
        let updated = SparLanguageServer::analyze_path_with_overlays(source, &main, &overlays);
        assert!(updated.errors.is_empty(), "{:?}", updated.errors);
        assert!(updated.spliced_import_symbols["a"].functions.contains_key("gamma"));
        assert!(updated.spliced_import_symbols["b"].functions.contains_key("beta"));
    }
}

impl SparLanguageServer {
    fn attach_package_locator(
        options: &mut CompileOptions,
        base_dir: &std::path::Path,
    ) -> Option<String> {
        let project_dir = base_dir.ancestors().find(|directory| {
            directory
                .join(spar::package::PACKAGE_MANIFEST_FILE)
                .is_file()
        });
        if let Some(project_dir) = project_dir {
            let lock_path = project_dir.join(spar::package::PACKAGE_LOCK_FILE);
            let locked = if let Ok(lockfile) = spar::package::Lockfile::read(&lock_path) {
                let store = spar::package::PackageStore::new(spar::package::StorePaths::from_env());
                options.locator = Some(spar::package::ModuleLocator::for_root(
                    lockfile.clone(),
                    store.clone(),
                ));
                Some((lockfile, store))
            } else {
                None
            };
            // Static signatures are safe to read on each edit: this never loads
            // or executes package machine code in the editor process.
            return spar::package::native::load_project_native_interfaces(
                project_dir,
                locked.as_ref().map(|(lock, store)| (lock, store)),
                &mut options.natives,
            )
            .err()
            .map(|error| error.to_string());
        }
        None
    }

    fn compile_options(base_dir: &std::path::Path) -> CompileOptions {
        let mut options = CompileOptions {
            base_dir: base_dir.to_path_buf(),
            evaluate: false,
            ..CompileOptions::default()
        };
        let _ = Self::attach_package_locator(&mut options, base_dir);
        options
    }

    fn compile_options_for_path_with_error(
        path: &std::path::Path,
    ) -> (CompileOptions, Option<String>) {
        let mut options = CompileOptions::for_path(path);
        options.evaluate = false;
        let error = Self::attach_package_locator(
            &mut options,
            path.parent().unwrap_or(std::path::Path::new(".")),
        );
        (options, error)
    }

    fn compile_options_for_path(path: &std::path::Path) -> CompileOptions {
        Self::compile_options_for_path_with_error(path).0
    }

    fn analyze(source: &str, base_dir: &std::path::Path) -> DocumentState {
        let compilation = Compiler::new(Self::compile_options(base_dir)).compile(source);
        let needs_repair = compilation.symbols.is_none();
        let mut state = Self::document_state(source, base_dir, compilation, &HashMap::new());
        if needs_repair {
            state.repaired_symbols =
                Self::repaired_symbols(source, Self::compile_options(base_dir));
        }
        state
    }

    fn analyze_path(source: &str, path: &std::path::Path) -> DocumentState {
        Self::analyze_path_with_overlays(source, path, &HashMap::new())
    }

    fn analyze_path_with_overlays(
        source: &str,
        path: &std::path::Path,
        overlays: &HashMap<PathBuf, String>,
    ) -> DocumentState {
        let base_dir = path.parent().unwrap_or(std::path::Path::new("."));
        let (mut options, interface_error) = Self::compile_options_for_path_with_error(path);
        options.lint_enabled = true;
        options.import_overlays = overlays.clone();
        let compilation = Compiler::new(options).compile(source);
        let needs_repair = compilation.symbols.is_none();
        let mut state = Self::document_state(source, base_dir, compilation, overlays);
        if let Some(message) = interface_error {
            state.errors.push(SparError::TypeError {
                message: format!("native interface: {message}"),
                hint: None,
                span: Span::new(0, 0, 1, 1),
            });
        }
        if needs_repair {
            let mut options = Self::compile_options_for_path(path);
            options.import_overlays = overlays.clone();
            state.repaired_symbols = Self::repaired_symbols(source, options);
        }
        state
    }

    fn document_state(
        source: &str,
        base_dir: &std::path::Path,
        compilation: Compilation,
        overlays: &HashMap<PathBuf, String>,
    ) -> DocumentState {
        let attributes = compilation.program.as_ref().map(|program| {
            spar::attributes::AttributeRegistry::collect_with_imports(
                program,
                &compilation.imports,
                Some(source),
            )
            .0
        });
        let mut import_jobs = Vec::new();
        let mut import_paths = HashMap::new();
        for (alias, loaded) in &compilation.imports {
            import_paths.insert(alias.clone(), loaded.resolved_path.clone());
            let full_path = &loaded.resolved_path;
            let Some(import_source) = overlays.get(full_path).cloned()
                .or_else(|| std::fs::read_to_string(full_path).ok()) else {
                continue;
            };
            let mut options = Self::compile_options_for_path(full_path);
            options.evaluate = false;
            options.locator = loaded.locator.clone();
            options.import_overlays = overlays.clone();
            import_jobs.push((alias.clone(), import_source, options));
        }
        let import_symbols = compile_import_symbols(import_jobs);

        // A fresh, pre-splice parse of `source` to recover the
        // Selective/TypeSelective import declarations
        // `expand_imports` already consumed out of `compilation.program` —
        // needed so go-to-definition/references can redirect a spliced-in
        // symbol to its real origin file/line instead of the local
        // (possibly retagged) span baked into the compiled AST.
        let mut spliced_import_decls = Vec::new();
        let mut spliced_import_jobs = Vec::new();
        let mut spliced_import_paths = HashMap::new();
        let resolution_options = Self::compile_options(base_dir);
        let mut resolution_loader = ImportLoader::new(base_dir);
        if let Some(locator) = resolution_options.locator {
            resolution_loader = resolution_loader.with_locator(locator);
        }
        if let Ok(tokens) = Lexer::new(source).tokenize() {
            if let Ok(raw_program) = Parser::new(tokens).parse() {
                for item in raw_program.items {
                    let spar::ast::TopLevelItem::Import(decl) = item else {
                        continue;
                    };
                    let decl = resolution_loader.normalize_import(&decl).unwrap_or(decl);
                    if matches!(
                        decl.kind,
                        spar::ast::ImportKind::Aliased(_)
                            | spar::ast::ImportKind::Bare(_)
                            | spar::ast::ImportKind::Schema
                    ) {
                        continue;
                    }
                    if let Ok(resolved) = resolution_loader.resolve_import(&decl) {
                        let full_path = resolved.path;
                        spliced_import_paths.insert(decl.path.clone(), full_path.clone());
                        if let Some(target_source) = overlays.get(&full_path).cloned()
                            .or_else(|| std::fs::read_to_string(&full_path).ok()) {
                            let mut options = Self::compile_options_for_path(&full_path);
                            options.evaluate = false;
                            options.locator = resolved.locator;
                            options.import_overlays = overlays.clone();
                            spliced_import_jobs.push((decl.path.clone(), target_source, options));
                        }
                    }
                    spliced_import_decls.push(decl);
                }
            }
        }
        let spliced_import_symbols = compile_import_symbols(spliced_import_jobs);

        DocumentState {
            source: source.to_string(),
            version: None,
            ast: compilation.program,
            attributes,
            symbols: compilation.symbols,
            import_symbols,
            import_paths,
            spliced_import_decls,
            spliced_import_symbols,
            spliced_import_paths,
            result: compilation.result,
            errors: compilation.errors,
            warnings: compilation.warnings,
            lints: compilation.lints,
            last_good_symbols: None,
            last_good_import_symbols: HashMap::new(),
            repaired_symbols: None,
        }
    }

    /// Symbols for a file that does not compile, taken from a copy with the
    /// offending statements blanked.
    fn repaired_symbols(source: &str, mut options: CompileOptions) -> Option<SymbolTable> {
        let mut text = repair_source(source)?;
        options.evaluate = false;
        // A resolve error (unknown name, wrong argument count) discards the whole symbol table, and
        // with it every completion and hover. Blank the failing statement and try again so the rest
        // of the file keeps its intelligence while the user fixes it.
        for _ in 0..6 {
            let compilation = Compiler::new(options.clone()).compile(&text);
            if let Some(symbols) = compilation.symbols {
                return Some(symbols);
            }
            let (start, missing_return) = compilation.errors.iter().find_map(|e| match e {
                SparError::ResolveError { message, span, .. } if span.end > span.start => {
                    Some((span.start, message.contains("does not guarantee a value is returned")))
                }
                _ => None,
            })?;
            let blanked = if missing_return {
                blank_function_around(&text, start)
            } else {
                blank_statement_around(&text, start)
            };
            if blanked == text {
                return None;
            }
            text = blanked;
        }
        None
    }

    async fn publish_diagnostics(&self, uri: Url, diags: Vec<Diagnostic>, version: Option<i32>) {
        self.client.publish_diagnostics(uri, diags, version).await;
    }

    async fn index_document(&self, uri: &Url, state: &DocumentState) {
        self.workspace_index
            .lock()
            .await
            .replace_document(uri, state);
    }

    async fn remove_indexed_document(&self, uri: &Url) {
        self.workspace_index.lock().await.remove_document(uri);
    }

    async fn open_import_overlays(&self) -> HashMap<PathBuf, String> {
        self.documents.lock().await.iter().filter_map(|(uri, state)| {
            let path = uri.to_file_path().ok()?.canonicalize().ok()?;
            Some((path, state.source.clone()))
        }).collect()
    }

    /// Re-analyse all direct importers of `canon` and push fresh diagnostics.
    /// Called from both did_save and did_change (when parse succeeds).
    async fn propagate_to_importers(&self, canon: &PathBuf) {
        let overlays = self.open_import_overlays().await;
        let importers_snapshot = {
            let map = self.importers.lock().await;
            map.get(canon).cloned().unwrap_or_default()
        };
        for importer_path in importers_snapshot {
            let Ok(uri2) = Url::from_file_path(&importer_path) else {
                continue;
            };
            // An importer that is open in the editor must be analysed from
            // its buffer, not from disk: diagnostics computed from stale
            // disk text land on the wrong lines (or vanish) in the buffer.
            let open_snapshot = self
                .documents
                .lock()
                .await
                .get(&uri2)
                .map(|document| (document.source.clone(), document.version));
            let src2 = match &open_snapshot {
                Some((source, _)) => source.clone(),
                None => match std::fs::read_to_string(&importer_path) {
                    Ok(source) => source,
                    Err(_) => continue,
                },
            };
            let analysis_overlays = overlays.clone();
            let mut state2 = match tokio::task::spawn_blocking(move || {
                Self::analyze_path_with_overlays(&src2, &importer_path, &analysis_overlays)
            }).await {
                Ok(state) => state,
                Err(error) => {
                    self.client.log_message(MessageType::ERROR, format!("spar importer analysis failed: {error}")).await;
                    continue;
                }
            };
            if let Some((source, version)) = open_snapshot {
                let mut docs = self.documents.lock().await;
                if !overlays.iter().all(|(path, text)| docs.iter().any(|(uri, state)|
                    uri.to_file_path().ok().and_then(|path| path.canonicalize().ok()).as_ref() == Some(path)
                        && &state.source == text)) { continue; }
                let Some(previous) = docs.get(&uri2) else { continue };
                // A newer didChange may have completed while this importer was
                // compiling. Never publish or index a stale snapshot.
                if previous.version != version || previous.source != source { continue; }
                state2.version = version;
                if state2.symbols.is_some() {
                    state2.last_good_symbols = state2.symbols.clone();
                    state2.last_good_import_symbols = state2.import_symbols.clone();
                } else {
                    state2.last_good_symbols = previous.last_good_symbols.clone();
                    state2.last_good_import_symbols = previous.last_good_import_symbols.clone();
                }
                let diags2 = state2.diagnostics();
                self.index_document(&uri2, &state2).await;
                docs.insert(uri2.clone(), state2);
                drop(docs);
                self.publish_diagnostics(uri2, diags2, version).await;
            } else {
                // A document opened during analysis owns its own state now.
                if self.documents.lock().await.contains_key(&uri2) { continue; }
                let diags2 = state2.diagnostics();
                self.index_document(&uri2, &state2).await;
                self.publish_diagnostics(uri2, diags2, None).await;
            }
        }
    }

    /// Updates the importers reverse map when `file_path` is opened/saved.
    /// `file_path` is the canonical absolute path of the file being analyzed.
    /// `imports` is the list of files it imports (from `extract_imported_paths`).
    async fn update_importers(&self, file_path: &PathBuf, imports: &[PathBuf]) {
        let mut map = self.importers.lock().await;
        // Remove this file from all existing importer sets (stale entries).
        for set in map.values_mut() {
            set.remove(file_path);
        }
        // Add fresh entries.
        for imported in imports {
            map.entry(imported.clone())
                .or_default()
                .insert(file_path.clone());
        }
    }

    async fn index_bundled_stdlib(&self) {
        for module in spar::bundled_stdlib_module_names() {
            let Some(path) = spar::resolve_bundled_stdlib_import(&module) else {
                continue;
            };
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let state = Self::analyze_path(&source, &path);
            let Ok(uri) = Url::from_file_path(&path) else {
                continue;
            };
            self.index_document(&uri, &state).await;
        }
    }

    async fn index_visible_package_modules(&self, project_dir: &std::path::Path) {
        let lock_path = project_dir.join(spar::package::PACKAGE_LOCK_FILE);
        let Ok(lockfile) = spar::package::Lockfile::read(&lock_path) else {
            return;
        };
        let store = spar::package::PackageStore::new(spar::package::StorePaths::from_env());
        let locator = spar::package::ModuleLocator::for_root(lockfile, store);
        let mut files = HashSet::<PathBuf>::new();

        fn walk_spar(dir: &std::path::Path, out: &mut HashSet<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk_spar(&path, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("spar") {
                    out.insert(path);
                }
            }
        }

        for alias in locator.visible_import_aliases() {
            let Some(entry) = locator.resolve_import(project_dir, &alias) else {
                continue;
            };
            if let Some(module_root) = entry.parent() {
                walk_spar(module_root, &mut files);
            } else {
                files.insert(entry);
            }
        }

        let mut files = files.into_iter().collect::<Vec<_>>();
        files.sort();
        for path in files {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let state = Self::analyze_path(&source, &path);
            let Ok(uri) = Url::from_file_path(&path) else {
                continue;
            };
            self.index_document(&uri, &state).await;
        }
    }

    async fn scan_workspace(&self, root: &std::path::Path) {
        let files = workspace_spar_files(root);

        // Index dependency modules declared by every Spar package represented
        // in this workspace. This is offline and lockfile-only, and lets
        // auto-import discover dependency exports before the user has manually
        // imported that package in the current file.
        let mut project_dirs = files
            .iter()
            .filter_map(|path| {
                path.ancestors()
                    .take_while(|ancestor| ancestor.starts_with(root))
                    .find(|ancestor| {
                        ancestor
                            .join(spar::package::PACKAGE_MANIFEST_FILE)
                            .is_file()
                    })
                    .map(std::path::Path::to_path_buf)
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        project_dirs.sort();
        for project_dir in project_dirs {
            self.index_visible_package_modules(&project_dir).await;
        }

        for path in files {
            let Ok(src) = std::fs::read_to_string(&path) else {
                continue;
            };
            let state = Self::analyze_path(&src, &path);
            if state.ast.is_some() {
                if let Ok(canon) = path.canonicalize() {
                    let imports = extract_imported_paths(&state);
                    self.update_importers(&canon, &imports).await;
                }
            }
            let Ok(uri) = Url::from_file_path(&path) else {
                continue;
            };
            // The startup scan reads disk; an open document already has an
            // index entry and diagnostics from its live buffer, which must
            // not be replaced by the on-disk version.
            if self.documents.lock().await.contains_key(&uri) {
                continue;
            }
            self.index_document(&uri, &state).await;
            let diags = state.diagnostics();
            self.publish_diagnostics(uri, diags, None).await;
        }
    }
}
