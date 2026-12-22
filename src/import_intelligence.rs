// ── Import/module IntelliSense ────────────────────────────────────────────────

fn import_symbol_id(uri: &Url, kind: IndexedSymbolKind, name: &str, span: &Span) -> String {
    SymbolId::new(uri, kind, name, span).0
}

fn completion_data(symbol_id: String, origin: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "spar-completion",
        "symbolId": symbol_id,
        "origin": origin,
    })
}

const IMPORT_EXPORTS_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

fn selective_import_completion_items(
    base_dir: &std::path::Path,
    path: &str,
    package: bool,
    type_only: bool,
    already: &HashSet<String>,
) -> Option<Vec<CompletionItem>> {
    let target = if package {
        spar::intel::ImportTarget::Package(path.to_string())
    } else {
        spar::intel::ImportTarget::File(path.to_string())
    };
    // The language server can afford more than the shell prompt's budget, and
    // a timeout must not look like "this module has no exports".
    let exports = match spar::intel::exports_of_with_budget(
        &target,
        base_dir,
        type_only,
        already,
        IMPORT_EXPORTS_BUDGET,
    ) {
        Ok(exports) => exports,
        Err(error) => {
            eprintln!("spar-ls: import completion for `{path}` failed: {error}");
            return None;
        }
    };
    let mut items = Vec::with_capacity(exports.len());
    for export in exports {
        let uri = Url::from_file_path(&export.file).ok()?;
        // A library that fails to compile still lists its names, with
        // `detail: None` and the declaration span; function-typed `export var`s
        // are `Callable` only when the checker could type them.
        let (indexed_kind, kind) = match export.kind {
            spar::intel::ExportKind::Callable => {
                (IndexedSymbolKind::Callable, CompletionItemKind::FUNCTION)
            }
            spar::intel::ExportKind::Function => {
                (IndexedSymbolKind::Function, CompletionItemKind::FUNCTION)
            }
            spar::intel::ExportKind::Variable => {
                (IndexedSymbolKind::Variable, CompletionItemKind::VARIABLE)
            }
            spar::intel::ExportKind::Struct => {
                (IndexedSymbolKind::Struct, CompletionItemKind::STRUCT)
            }
            spar::intel::ExportKind::Enum => (IndexedSymbolKind::Enum, CompletionItemKind::ENUM),
            spar::intel::ExportKind::Type => (IndexedSymbolKind::Type, CompletionItemKind::CLASS),
            spar::intel::ExportKind::Group => {
                (IndexedSymbolKind::FunctionGroup, CompletionItemKind::MODULE)
            }
        };
        items.push(CompletionItem {
            label: export.name.clone(),
            kind: Some(kind),
            detail: export.detail,
            filter_text: Some(export.name.clone()),
            data: Some(completion_data(
                import_symbol_id(&uri, indexed_kind, &export.name, &export.span),
                path,
            )),
            documentation: export.doc.map(|value| {
                Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value })
            }),
            ..Default::default()
        });
    }
    Some(items)
}

fn package_import_path_labels(base_dir: &std::path::Path, prefix: &str) -> Vec<String> {
    let options = SparLanguageServer::compile_options(base_dir);
    let Some(locator) = options.locator else { return Vec::new(); };
    let mut labels = Vec::new();

    let (alias_prefix, submodule_prefix) = match prefix.split_once('/') {
        Some((alias, rest)) => (alias, Some(rest)),
        None => (prefix, None),
    };

    if submodule_prefix.is_none() {
        labels.extend(
            locator
                .visible_import_aliases()
                .into_iter()
                .filter(|alias| alias.starts_with(alias_prefix)),
        );
        return labels;
    }

    let Some(alias) = locator
        .visible_import_aliases()
        .into_iter()
        .find(|alias| alias == alias_prefix)
    else {
        return labels;
    };
    let Some(entry) = locator.resolve_import(base_dir, &alias) else {
        return labels;
    };
    let Some(module_root) = entry.parent() else { return labels; };
    let submodule_prefix = submodule_prefix.unwrap_or_default();
    let slash = submodule_prefix.rfind('/');
    let (dir_prefix, leaf_prefix) = match slash {
        Some(index) => (&submodule_prefix[..=index], &submodule_prefix[index + 1..]),
        None => ("", submodule_prefix),
    };
    let search_dir = if dir_prefix.is_empty() {
        module_root.to_path_buf()
    } else {
        module_root.join(dir_prefix)
    };
    if !search_dir.canonicalize().ok().is_some_and(|path| {
        module_root.canonicalize().ok().is_some_and(|root| path.starts_with(root))
    }) {
        return labels;
    }
    if let Ok(entries) = std::fs::read_dir(search_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().ok().is_none_or(|kind| kind.is_symlink()) { continue; }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue; };
            if !name.starts_with(leaf_prefix) { continue; }
            if path.is_dir() {
                labels.push(format!("{alias}/{dir_prefix}{name}/"));
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("spar") {
                let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
                labels.push(format!("{alias}/{dir_prefix}{stem}"));
            }
        }
    }
    labels
}

fn import_path_completion_items(
    base_dir: &std::path::Path,
    prefix: &str,
    package: bool,
) -> Vec<CompletionItem> {
    let prefix = prefix.replace("::", "/");
    let prefix = prefix.as_str();
    if prefix.starts_with('/') || prefix.split('/').any(|segment| segment == ".." || segment == ".") {
        return Vec::new();
    }
    let mut labels = Vec::<String>::new();
    if package {
        if prefix.is_empty() || "std".starts_with(prefix) || prefix.starts_with("std/") {
            labels.extend(
                spar::bundled_stdlib_module_names()
                    .into_iter()
                    .filter(|label| label.starts_with(prefix)),
            );
        }
        labels.extend(package_import_path_labels(base_dir, prefix));
    } else {
        let slash = prefix.rfind('/');
        let (dir_prefix, leaf_prefix) = match slash {
            Some(index) => (&prefix[..=index], &prefix[index + 1..]),
            None => ("", prefix),
        };
        let candidate = spar::ast::ImportDecl {
            path: format!("{dir_prefix}__spar_completion__"),
            package: false,
            path_or_symbol: false,
            kind: spar::ast::ImportKind::Bare(None),
            span: spar::Span::dummy(),
        };
        let search_dir = spar::loader::ImportLoader::new(base_dir)
            .resolve_import(&candidate).ok()
            .and_then(|resolved| resolved.path.parent().map(std::path::Path::to_path_buf));
        if let Some(search_dir) = search_dir {
        if let Ok(entries) = std::fs::read_dir(search_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().ok().is_none_or(|kind| kind.is_symlink()) { continue; }
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue; };
                if !name.starts_with(leaf_prefix) { continue; }
                if path.is_dir() {
                    labels.push(format!("{dir_prefix}{name}/"));
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("spar") {
                    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
                    labels.push(format!("{dir_prefix}{stem}"));
                }
            }
        }
        }
    }
    labels.sort();
    labels.dedup();
    let mut items = labels
        .into_iter()
        .map(|label| CompletionItem {
            label: label.replace('/', "::"),
            kind: Some(CompletionItemKind::MODULE),
            insert_text: Some(label.replace('/', "::")),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    if let Some((module, leaf)) = prefix.rsplit_once('/') {
        let module_is_file = package || spar::loader::ImportLoader::new(base_dir).resolve_import(&spar::ast::ImportDecl {
            path: module.into(), package: false, path_or_symbol: false,
            kind: spar::ast::ImportKind::Bare(None), span: spar::Span::dummy(),
        }).is_ok_and(|resolved| resolved.path.is_file());
        if module_is_file {
        if let Some(exports) = selective_import_completion_items(base_dir, module, package, false, &HashSet::new()) {
            for mut export in exports.into_iter().filter(|item| item.label.starts_with(leaf)) {
                export.insert_text = Some(format!("{}::{}", module.replace('/', "::"), export.label));
                items.push(export);
            }
        }
        }
    }
    items
}

fn enrich_completion_from_index(
    mut item: CompletionItem,
    index: &WorkspaceIndex,
    include_detail: bool,
    include_documentation: bool,
) -> CompletionItem {
    let Some(data) = item.data.as_ref() else { return item; };
    let Some(symbol_id) = data.get("symbolId").and_then(|value| value.as_str()) else { return item; };
    let Some(symbol) = index.find_by_id(symbol_id) else { return item; };
    if include_detail && item.detail.is_none() {
        item.detail = symbol.detail.clone();
    }
    if include_documentation && item.documentation.is_none() {
        let origin = symbol.container_name.clone().unwrap_or_else(|| symbol.uri.to_string());
        let mut value = symbol.documentation.clone().unwrap_or_else(|| {
            format!("**Spar {}** `{}`", symbol.kind.as_key(), symbol.name)
        });
        if !value.is_empty() {
            value.push_str("\n\n");
        }
        value.push_str(&format!("Defined in `{origin}`"));
        item.documentation = Some(Documentation::MarkupContent(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }));
    }
    item
}
