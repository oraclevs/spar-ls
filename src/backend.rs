// ── LSP Server ────────────────────────────────────────────────────────────────

struct SparLanguageServer {
    client: Client,
    documents: Mutex<HashMap<Url, DocumentState>>,
    importers: Mutex<HashMap<PathBuf, HashSet<PathBuf>>>,
    workspace_root: Mutex<Option<PathBuf>>,
    workspace_index: Mutex<WorkspaceIndex>,
    client_features: Mutex<ClientFeatureSupport>,
}

#[cfg(test)]
mod editor_evaluation_tests {
    use super::*;

    #[test]
    fn document_analysis_never_evaluates_source() {
        let root = tempfile::tempdir().unwrap();
        assert!(!SparLanguageServer::compile_options(root.path()).evaluate);
        assert!(!SparLanguageServer::compile_options_for_path(&root.path().join("main.spar")).evaluate);
        let state = SparLanguageServer::analyze("var sparOutput: Record = { answer: 42; };", root.path());
        assert!(state.errors.is_empty(), "{:#?}", state.errors);
        assert!(state.result.is_none());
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
        let mut state = Self::document_state(source, base_dir, compilation);
        if needs_repair {
            state.repaired_symbols =
                Self::repaired_symbols(source, Self::compile_options(base_dir));
        }
        state
    }

    fn analyze_path(source: &str, path: &std::path::Path) -> DocumentState {
        let base_dir = path.parent().unwrap_or(std::path::Path::new("."));
        let (options, interface_error) = Self::compile_options_for_path_with_error(path);
        let compilation = Compiler::new(options).compile(source);
        let needs_repair = compilation.symbols.is_none();
        let mut state = Self::document_state(source, base_dir, compilation);
        if let Some(message) = interface_error {
            state.errors.push(SparError::TypeError {
                message: format!("native interface: {message}"),
                hint: None,
                span: Span::new(0, 0, 1, 1),
            });
        }
        if needs_repair {
            state.repaired_symbols =
                Self::repaired_symbols(source, Self::compile_options_for_path(path));
        }
        state
    }

    fn document_state(
        source: &str,
        base_dir: &std::path::Path,
        compilation: Compilation,
    ) -> DocumentState {
        let mut import_symbols = HashMap::new();
        let mut import_paths = HashMap::new();
        for (alias, loaded) in &compilation.imports {
            import_paths.insert(alias.clone(), loaded.resolved_path.clone());
            let full_path = &loaded.resolved_path;
            let Ok(import_source) = std::fs::read_to_string(full_path) else {
                continue;
            };
            let mut options = Self::compile_options_for_path(full_path);
            options.evaluate = false;
            options.locator = loaded.locator.clone();
            let imported = Compiler::new(options).compile(&import_source);
            if let Some(symbols) = imported.symbols {
                import_symbols.insert(alias.clone(), symbols);
            }
        }

        // A fresh, pre-splice parse of `source` to recover the
        // Selective/TypeSelective import declarations
        // `expand_imports` already consumed out of `compilation.program` —
        // needed so go-to-definition/references can redirect a spliced-in
        // symbol to its real origin file/line instead of the local
        // (possibly retagged) span baked into the compiled AST.
        let mut spliced_import_decls = Vec::new();
        let mut spliced_import_symbols = HashMap::new();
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
                        if let Ok(target_source) = std::fs::read_to_string(&full_path) {
                            let mut options = Self::compile_options_for_path(&full_path);
                            options.evaluate = false;
                            options.locator = resolved.locator;
                            let target = Compiler::new(options).compile(&target_source);
                            if let Some(symbols) = target.symbols {
                                spliced_import_symbols.insert(decl.path.clone(), symbols);
                            }
                        }
                    }
                    spliced_import_decls.push(decl);
                }
            }
        }

        DocumentState {
            source: source.to_string(),
            ast: compilation.program,
            symbols: compilation.symbols,
            import_symbols,
            import_paths,
            spliced_import_decls,
            spliced_import_symbols,
            spliced_import_paths,
            result: compilation.result,
            errors: compilation.errors,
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
            let start = compilation.errors.iter().find_map(|e| match e {
                SparError::ResolveError { span, .. } if span.end > span.start => Some(span.start),
                _ => None,
            })?;
            let blanked = blank_statement_around(&text, start);
            if blanked == text {
                return None;
            }
            text = blanked;
        }
        None
    }

    async fn publish_diagnostics(&self, uri: Url, diags: Vec<Diagnostic>) {
        self.client.publish_diagnostics(uri, diags, None).await;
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

    /// Re-analyse all direct importers of `canon` and push fresh diagnostics.
    /// Called from both did_save and did_change (when parse succeeds).
    async fn propagate_to_importers(&self, canon: &PathBuf) {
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
            let open_source = self
                .documents
                .lock()
                .await
                .get(&uri2)
                .map(|document| document.source.clone());
            let is_open = open_source.is_some();
            let src2 = match open_source {
                Some(source) => source,
                None => match std::fs::read_to_string(&importer_path) {
                    Ok(source) => source,
                    Err(_) => continue,
                },
            };
            let mut state2 = Self::analyze_path(&src2, &importer_path);
            self.index_document(&uri2, &state2).await;
            let diags2 = state2.diagnostics();
            if is_open {
                let mut docs = self.documents.lock().await;
                if let Some(previous) = docs.get(&uri2) {
                    if state2.symbols.is_some() {
                        state2.last_good_symbols = state2.symbols.clone();
                        state2.last_good_import_symbols = state2.import_symbols.clone();
                    } else {
                        state2.last_good_symbols = previous.last_good_symbols.clone();
                        state2.last_good_import_symbols = previous.last_good_import_symbols.clone();
                    }
                }
                docs.insert(uri2.clone(), state2);
            }
            self.publish_diagnostics(uri2, diags2).await;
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
        use std::fs;
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("spar") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(root, &mut files);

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
            self.publish_diagnostics(uri, diags).await;
        }
    }
}
