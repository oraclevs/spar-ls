// ── Completion builders ───────────────────────────────────────────────────────

fn keyword_items() -> Vec<CompletionItem> {
    let mut items: Vec<CompletionItem> = spar::intel::scope::KEYWORDS
        .iter()
        .map(|kw| CompletionItem {
            label: kw.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            ..Default::default()
        })
        .collect();
    items.push(CompletionItem {
        label: "const fn".into(),
        kind: Some(CompletionItemKind::KEYWORD),
        detail: Some("compile-time function".into()),
        insert_text: Some("const fn ".into()),
        ..Default::default()
    });
    items
}

fn package_metadata_completion_items(
    path: &std::path::Path,
    source: &str,
    offset: usize,
) -> Option<Vec<CompletionItem>> {
    let file_name = path.file_name()?.to_str()?;
    let prefix = source.get(..offset)?;
    if file_name == spar::package::PACKAGE_MANIFEST_FILE {
        return record_manifest_completion(prefix);
    }
    let (struct_at, manifest_struct) = [
        "Package",
        "Dependencies",
        "Overrides",
        "Native",
        "Runtime",
        "Lock",
    ]
    .into_iter()
    .filter_map(|name| prefix.rfind(&format!("struct {name}")).map(|at| (at, name)))
    .max_by_key(|(at, _)| *at)?;
    let struct_prefix = &prefix[struct_at..];
    if struct_prefix.matches('{').count() <= struct_prefix.matches('}').count() {
        return None;
    }

    let current_line = prefix.rsplit_once('\n').map_or(prefix, |(_, line)| line);
    if file_name == spar::package::PACKAGE_MANIFEST_FILE
        && manifest_struct == "Package"
        && current_line.contains("kind:")
    {
        return Some(value_items(&["application", "library", "config"]));
    }
    if file_name == spar::package::PACKAGE_MANIFEST_FILE && manifest_struct == "Runtime" {
        let typed_key = current_line.split_once(':').map(|(key, _)| key.trim());
        if let Some((_, "bool", _, _)) = spar::runtime_config::KEYS
            .iter()
            .find(|(key, ..)| Some(*key) == typed_key)
        {
            return Some(value_items(&["true", "false"]));
        }
        if typed_key.is_some() {
            return None;
        }
        return Some(
            spar::runtime_config::KEYS
                .iter()
                .filter(|(key, ..)| !struct_prefix.contains(&format!("{key}:")))
                .map(|(key, ty, _, doc)| CompletionItem {
                    label: (*key).to_string(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(format!(
                        "{ty} — replaces the matching SPAR_* environment variable"
                    )),
                    documentation: Some(Documentation::String((*doc).to_string())),
                    insert_text: Some(match *ty {
                        "bool" => format!("{key}: bool = ${{1|true,false|}};"),
                        "int" => format!("{key}: int = ${{1:1}};"),
                        _ => format!("{key}: string = \"$1\";"),
                    }),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if file_name == spar::package::PACKAGE_LOCK_FILE && current_line.contains("sourceKind:") {
        return Some(value_items(&["github", "path"]));
    }

    let fields: &[(&str, &str)] = match (file_name, manifest_struct) {
        (spar::package::PACKAGE_MANIFEST_FILE, "Package") => &[
            ("name", "name: \"${1:package-name}\";"),
            ("version", "version: \"${1:0.1.0}\";"),
            ("kind", "kind: \"${1:application}\";"),
            ("entry", "entry: \"${1:src/main.spar}\";"),
        ],
        (spar::package::PACKAGE_MANIFEST_FILE, "Native") => &[
            ("module", "module: string = \"${1:nativeModule}\";"),
            ("abi", "abi: string = \"spar-native-1\";"),
            (
                "capabilities",
                "capabilities: string = \"${1:strings,bytes,resources}\";",
            ),
            (
                "interface",
                "interface: string = \"${1:native/interface.json}\";",
            ),
            (
                "linuxX8664Gnu",
                "linuxX8664Gnu: string = \"${1:native/linux_x86_64_gnu/module.so}\";",
            ),
            (
                "linuxX8664Musl",
                "linuxX8664Musl: string = \"${1:native/linux_x86_64_musl/module.so}\";",
            ),
            (
                "linuxAarch64Gnu",
                "linuxAarch64Gnu: string = \"${1:native/linux_aarch64_gnu/module.so}\";",
            ),
            (
                "macosX8664",
                "macosX8664: string = \"${1:native/macos_x86_64/module.dylib}\";",
            ),
            (
                "macosAarch64",
                "macosAarch64: string = \"${1:native/macos_aarch64/module.dylib}\";",
            ),
            (
                "windowsX8664Msvc",
                "windowsX8664Msvc: string = \"${1:native/windows_x86_64_msvc/module.dll}\";",
            ),
        ],
        (spar::package::PACKAGE_MANIFEST_FILE, "Dependencies") => &[
            (
                "github dependency",
                "${1:alias}: string = \"github:${2:owner/repository@1.0.0}\";",
            ),
            (
                "local dependency",
                "${1:alias}: string = \"path:${2:../package}\";",
            ),
        ],
        (spar::package::PACKAGE_MANIFEST_FILE, "Overrides") => &[(
            "local override",
            "${1:alias}: string = \"path:${2:../package}\";",
        )],
        (spar::package::PACKAGE_LOCK_FILE, "Lock") => &[
            ("formatVersion", "formatVersion: 1;"),
            ("root", "root: [SparLockedDependency] = [$1];"),
            ("packages", "packages: [SparLockedPackage] = [$1];"),
        ],
        _ => return None,
    };
    Some(
        fields
            .iter()
            .filter(|(label, _)| {
                label.contains(' ') || !struct_prefix.contains(&format!("{label}:"))
            })
            .map(|(label, insert_text)| CompletionItem {
                label: (*label).to_string(),
                kind: Some(CompletionItemKind::FIELD),
                insert_text: Some((*insert_text).to_string()),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            })
            .collect(),
    )
}

fn record_manifest_completion(prefix: &str) -> Option<Vec<CompletionItem>> {
    let manifest = &prefix[prefix.rfind("var sparConfig: Record")?..];
    let mut open_braces = Vec::new();
    for (offset, byte) in masked_code(manifest).bytes().enumerate() {
        match byte {
            b'{' => open_braces.push(offset),
            b'}' => { open_braces.pop(); }
            _ => {}
        }
    }
    let depth = open_braces.len();
    if depth == 0 {
        return None;
    }
    let line = prefix.rsplit_once('\n').map_or(prefix, |(_, line)| line);
    if depth == 1 {
        if line.contains("kind:") {
            return Some(value_items(&["application", "library", "config"]));
        }
        return Some(
            spar::package::metadata::MANIFEST_FIELDS
                .iter()
                .filter(|field| !manifest.contains(&format!("{}:", field.name)))
                .map(|field| CompletionItem {
                    label: field.name.into(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(field.ty.into()),
                    documentation: Some(Documentation::String(field.docs.into())),
                    insert_text: Some(match field.ty {
                        "string" => format!("{}: \"$1\";", field.name),
                        _ => format!("{}: {{ $1 }};", field.name),
                    }),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    ..Default::default()
                })
                .collect(),
        );
    }
    let open = *open_braces.last()?;
    let section = manifest[..open]
        .trim_end()
        .strip_suffix(':')?
        .split_whitespace()
        .last()?;
    if section == "lints" {
        return Some(["errors", "warnings"].into_iter()
            .filter(|name| !manifest[open..].contains(&format!("{name}:")))
            .map(|name| CompletionItem {
                label: name.into(),
                kind: Some(CompletionItemKind::FIELD),
                detail: Some("lint levels".into()),
                insert_text: Some(format!("{name}: {{ $1 }};")),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            }).collect());
    }
    if matches!(section, "errors" | "warnings") && manifest[..open].contains("lints:") {
        if let Some((name, _)) = line.trim().split_once(':') {
            if spar::lints::rule(name.trim()).is_some() || spar::lints::group(name.trim()).is_some() {
                return Some(value_items(&["true", "false"]));
            }
        }
        let lint_section = &manifest[manifest.rfind("lints:")?..];
        return Some(spar::lints::RULES.iter()
            .filter(|rule| !lint_section.contains(&format!("{}:", rule.name)))
            .map(|rule| CompletionItem {
                label: rule.name.into(),
                kind: Some(CompletionItemKind::FIELD),
                detail: Some(format!("{} · default {:?}", rule.code, rule.default)),
                documentation: Some(Documentation::String(rule.explanation.into())),
                insert_text: Some(format!("{}: true;", rule.name)),
                ..Default::default()
            }).collect());
    }
    if section == "native" {
        return Some(
            ["module", "abi", "capabilities", "interface"]
                .into_iter()
                .chain(spar::package::manifest::NATIVE_TARGETS.iter().copied())
                .filter(|name| !manifest[open..].contains(&format!("{name}:")))
                .map(|name| CompletionItem {
                    label: name.into(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some("string".into()),
                    insert_text: Some(format!("{name}: \"$1\";")),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if section == "runtime" {
        if let Some((_, "bool", _, _)) = spar::runtime_config::KEYS
            .iter()
            .find(|(key, ..)| line.trim_start().starts_with(&format!("{key}:")))
        {
            return Some(value_items(&["true", "false"]));
        }
        return Some(
            spar::runtime_config::KEYS
                .iter()
                .filter(|(key, ..)| !manifest[open..].contains(&format!("{key}:")))
                .map(|(key, ty, _, doc)| CompletionItem {
                    label: (*key).into(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some((*ty).into()),
                    documentation: Some(Documentation::String((*doc).into())),
                    insert_text: Some(format!("{key}: $1;")),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if section == "env" && line.contains("getEnvOr(") {
        return Some(
            ["key", "fallback"]
                .into_iter()
                .filter(|name| !line.contains(&format!("{name}:")))
                .map(|name| CompletionItem {
                    label: name.into(),
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(
                        if name == "key" {
                            "string"
                        } else {
                            "scalar matching the env value"
                        }
                        .into(),
                    ),
                    insert_text: Some(format!("{name}:$1")),
                    insert_text_format: Some(InsertTextFormat::SNIPPET),
                    ..Default::default()
                })
                .collect(),
        );
    }
    None
}

/// Hover docs for a key inside `sparConfig.runtime`.
pub(crate) fn runtime_key_hover_at(
    path: &std::path::Path,
    source: &str,
    offset: usize,
) -> Option<String> {
    if path.file_name()?.to_str()? != spar::package::PACKAGE_MANIFEST_FILE {
        return None;
    }
    let prefix = source.get(..offset.min(source.len()))?;
    let manifest_at = prefix.rfind("var sparConfig: Record")?;
    let struct_at = prefix.rfind("runtime:")?;
    if struct_at < manifest_at {
        return None;
    }
    let struct_prefix = &prefix[struct_at..];
    if struct_prefix.matches('{').count() <= struct_prefix.matches('}').count() {
        return None;
    }
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[offset.min(source.len())..]
        .find('\n')
        .map_or(source.len(), |i| offset + i);
    let line = &source[line_start..line_end];
    let key = line.split_once(':')?.0.trim();
    // Only when the cursor is on the key itself.
    if offset > line_start + line.find(key)? + key.len() {
        return None;
    }
    let (name, ty, env, doc) = spar::runtime_config::KEYS
        .iter()
        .find(|(k, ..)| *k == key)?;
    Some(format!(
        "**`{name}`**: `{ty}`\n\n{doc}\n\nEnvironment variable: `{env}`. Precedence: `--runtime {name}=…` flag > environment > this manifest > default."
    ))
}

fn value_items(values: &[&str]) -> Vec<CompletionItem> {
    values
        .iter()
        .map(|value| CompletionItem {
            label: (*value).to_string(),
            kind: Some(CompletionItemKind::VALUE),
            insert_text: Some((*value).to_string()),
            ..Default::default()
        })
        .collect()
}

// ── Structured-pipe completion ─────────────────────────────────────────────

/// Return the byte offsets of top-level value-pipe operators in `text`. Strings and
/// comments are already blanked by `masked_code`; nesting keeps pipes inside
/// call arguments/closures from being mistaken for the current pipeline.
fn structured_pipe_statement_start(source: &str, offset: usize) -> usize {
    let end = offset.min(source.len());
    let masked = masked_code(&source[..end]);
    let bytes = masked.as_bytes();
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut index = bytes.len();
    while index > 0 {
        index -= 1;
        match bytes[index] {
            b')' => paren += 1,
            b'(' if paren > 0 => paren -= 1,
            b']' => bracket += 1,
            b'[' if bracket > 0 => bracket -= 1,
            b'}' => brace += 1,
            b'{' if brace > 0 => brace -= 1,
            b';' if paren == 0 && bracket == 0 && brace == 0 => return index + 1,
            b'{' if paren == 0 && bracket == 0 && brace == 0 => return index + 1,
            _ => {}
        }
    }
    0
}

fn top_level_structured_pipes(text: &str) -> Vec<usize> {
    let masked = masked_code(text);
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b'{' => brace += 1,
            b'}' => brace = (brace - 1).max(0),
            b'|' if paren == 0
                && bracket == 0
                && brace == 0
                && bytes.get(index + 1) != Some(&b'|')
                && (index == 0 || bytes[index - 1] != b'|') =>
            {
                out.push(index);
                index += pipe_operator_width(text, index);
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    out
}

fn pipe_operator_width(text: &str, at: usize) -> usize {
    if text.as_bytes().get(at + 1) == Some(&b'>') {
        2
    } else {
        1
    }
}

fn strip_pipeline_assignment_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("return ") {
        return rest.trim();
    }
    // Only a statement-level assignment separates the expression; a scope
    // may contain its own local assignments before the pipe.
    let masked = masked_code(trimmed);
    let bytes = masked.as_bytes();
    let mut candidate = None;
    let (mut paren, mut bracket, mut brace) = (0i32, 0i32, 0i32);
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b'{' => brace += 1,
            b'}' => brace -= 1,
            _ => {}
        }
        if paren != 0 || bracket != 0 || brace != 0 {
            continue;
        }
        if *byte != b'=' {
            continue;
        }
        let previous = index.checked_sub(1).and_then(|at| bytes.get(at)).copied();
        let next = bytes.get(index + 1).copied();
        if previous != Some(b'=')
            && previous != Some(b'!')
            && previous != Some(b'<')
            && previous != Some(b'>')
            && next != Some(b'=')
            && next != Some(b'>')
        {
            candidate = Some(index);
        }
    }
    candidate.map_or(trimmed, |at| trimmed[at + 1..].trim())
}

fn parse_chain_text(text: &str) -> Option<Chain> {
    let lexed = Lexer::new(text.trim()).tokenize().ok()?;
    let tokens = lexed.iter().map(|token| &token.token).collect::<Vec<_>>();
    parse_chain_tokens(&tokens, 0)
}

fn atomic_pipeline_input_type(
    text: &str,
    source: &str,
    at: usize,
    symbols: &SymbolTable,
) -> Option<SparType> {
    let text = strip_pipeline_assignment_prefix(text);
    if let Some(chain) = parse_chain_text(text) {
        let scope = local_names_at(source, at);
        if let Some(ty) = type_of_chain(&chain, &scope, symbols, 0) {
            return Some(ty);
        }
    }

    let trimmed = text.trim();
    if trimmed == "true" || trimmed == "false" {
        return Some(SparType::Bool);
    }
    if trimmed.parse::<i64>().is_ok() {
        return Some(SparType::Int);
    }
    if trimmed.parse::<f64>().is_ok() && trimmed.contains('.') {
        return Some(SparType::Float);
    }
    if trimmed.starts_with('"') && trimmed.ends_with('"') {
        return Some(SparType::Str);
    }

    // A simple function/constructor call is enough to keep chained pipeline
    // completion type-aware without reparsing the user's incomplete statement.
    if let Some(open) = trimmed.find('(') {
        let name = trimmed[..open].trim();
        if name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == ':')
        {
            if let Some(entry) = symbols
                .functions
                .get(name)
                .or_else(|| symbols.imported_functions.get(name))
            {
                return Some(entry.ret.clone());
            }
            let path = vec![name.to_string()];
            if symbols.structs.contains_key(&path) {
                return Some(SparType::Named(name.to_string()));
            }
        }
    }
    None
}

fn bind_pipeline_type_parameters(
    expected: &SparType,
    actual: &SparType,
    bindings: &mut HashMap<String, SparType>,
) -> bool {
    match expected {
        SparType::TypeParameter(name) => match bindings.get(name) {
            Some(bound) => bound == actual,
            None => {
                bindings.insert(name.clone(), actual.clone());
                true
            }
        },
        SparType::List(expected_inner) => match actual {
            SparType::List(actual_inner) => {
                bind_pipeline_type_parameters(expected_inner, actual_inner, bindings)
            }
            SparType::Applied { name, arguments } if name == "List" && arguments.len() == 1 => {
                bind_pipeline_type_parameters(expected_inner, &arguments[0], bindings)
            }
            _ => false,
        },
        SparType::Applied { name, arguments } => match actual {
            SparType::Applied {
                name: actual_name,
                arguments: actual_arguments,
            } if name == actual_name && arguments.len() == actual_arguments.len() => arguments
                .iter()
                .zip(actual_arguments)
                .all(|(expected, actual)| {
                    bind_pipeline_type_parameters(expected, actual, bindings)
                }),
            SparType::List(actual_inner) if name == "List" && arguments.len() == 1 => {
                bind_pipeline_type_parameters(&arguments[0], actual_inner, bindings)
            }
            _ => false,
        },
        SparType::Function {
            params,
            return_type,
        } => match actual {
            SparType::Function {
                params: actual_params,
                return_type: actual_return,
            } if params.len() == actual_params.len() => {
                params.iter().zip(actual_params).all(|(expected, actual)| {
                    expected.name == actual.name
                        && bind_pipeline_type_parameters(&expected.ty, &actual.ty, bindings)
                }) && bind_pipeline_type_parameters(return_type, actual_return, bindings)
            }
            _ => false,
        },
        _ => expected == actual,
    }
}

fn substitute_pipeline_type(ty: &SparType, bindings: &HashMap<String, SparType>) -> SparType {
    match ty {
        SparType::TypeParameter(name) => bindings.get(name).cloned().unwrap_or_else(|| ty.clone()),
        SparType::List(inner) => {
            SparType::List(Box::new(substitute_pipeline_type(inner, bindings)))
        }
        SparType::Applied { name, arguments } => SparType::Applied {
            name: name.clone(),
            arguments: arguments
                .iter()
                .map(|argument| substitute_pipeline_type(argument, bindings))
                .collect(),
        },
        SparType::Function {
            params,
            return_type,
        } => SparType::Function {
            params: params
                .iter()
                .map(|param| spar::ast::CallableParamType {
                    name: param.name.clone(),
                    ty: substitute_pipeline_type(&param.ty, bindings),
                })
                .collect(),
            return_type: Box::new(substitute_pipeline_type(return_type, bindings)),
        },
        _ => ty.clone(),
    }
}

fn pipeline_function_result(
    entry: &FunctionEntry,
    input: &SparType,
) -> Option<(Vec<(String, SparType)>, SparType)> {
    let (_, first) = entry.params.first()?;
    if !spar::typechecker::pipe_type_accepts(first, input) {
        return None;
    }
    let mut bindings = HashMap::new();
    let _ = bind_pipeline_type_parameters(first, input, &mut bindings);
    let remaining = entry
        .params
        .iter()
        .skip(1)
        .map(|(name, ty)| (name.clone(), substitute_pipeline_type(ty, &bindings)))
        .collect();
    let output = substitute_pipeline_type(&entry.ret, &bindings);
    Some((remaining, output))
}

fn pipeline_callable_result(ty: &SparType, input: &SparType) -> Option<(Vec<SparType>, SparType)> {
    let SparType::Function {
        params,
        return_type,
    } = ty
    else {
        return None;
    };
    let first = params.first()?;
    if !spar::typechecker::pipe_type_accepts(&first.ty, input) {
        return None;
    }
    let mut bindings = HashMap::new();
    let _ = bind_pipeline_type_parameters(&first.ty, input, &mut bindings);
    Some((
        params
            .iter()
            .skip(1)
            .map(|param| substitute_pipeline_type(&param.ty, &bindings))
            .collect(),
        substitute_pipeline_type(return_type, &bindings),
    ))
}

fn pipeline_stage_name(stage: &str) -> Option<&str> {
    let trimmed = stage.trim();
    let end = trimmed.find('(').unwrap_or(trimmed.len());
    let name = trimmed[..end].trim();
    (!name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == ':'))
    .then_some(name)
}

fn infer_pipeline_prefix_type(
    text: &str,
    source: &str,
    absolute_start: usize,
    symbols: &SymbolTable,
) -> Option<SparType> {
    // Ask the compiler first: it owns generic substitution, unions, scope
    // tails, and every previous stage's result type.
    let expression = strip_pipeline_assignment_prefix(text);
    let wrapped = format!("fn __sparPipelineInput() -> void {{ {expression}; }};");
    if let Ok(tokens) = Lexer::new(&wrapped).tokenize() {
        if let Ok(program) = Parser::new(tokens).parse() {
            if let Some(TopLevelItem::Function(function)) = program.items.first() {
                if let Some(FuncStmt::Expression(value, _)) = function.body.stmts.first() {
                    if let Some(ty) = TypeChecker::infer_expression(value, symbols) {
                        return Some(ty);
                    }
                }
            }
        }
    }

    let pipes = top_level_structured_pipes(text);
    let mut segments = Vec::new();
    let mut start = 0usize;
    for pipe in &pipes {
        segments.push(&text[start..*pipe]);
        start = *pipe + pipe_operator_width(text, *pipe);
    }
    segments.push(&text[start..]);
    let mut current = atomic_pipeline_input_type(
        segments.first()?.trim(),
        source,
        absolute_start + text.len(),
        symbols,
    )?;
    for stage in segments.iter().skip(1) {
        let name = pipeline_stage_name(stage)?;
        if let Some(entry) = symbols
            .functions
            .get(name)
            .or_else(|| symbols.imported_functions.get(name))
        {
            let mut results = std::iter::once(entry)
                .chain(symbols.overloads.get(name).into_iter().flatten())
                .filter_map(|entry| pipeline_function_result(entry, &current));
            let result = results.next()?;
            if results.next().is_some() { return None; }
            current = result.1;
            continue;
        }
        let callable = match symbols.globals.get(name) {
            Some(GlobalEntry::Var { ty, .. }) => ty,
            _ => return None,
        };
        current = pipeline_callable_result(callable, &current)?.1;
    }
    Some(current)
}

fn compiler_type_of_pipeline_prefix(
    prefix: &str,
    absolute_start: usize,
    map: &spar::typechecker::TypeMap,
) -> Option<SparType> {
    let expression = strip_pipeline_assignment_prefix(prefix);
    let relative_start = prefix.rfind(expression)?;
    let start = absolute_start + relative_start;
    let end = start + expression.len();
    map.expressions
        .iter()
        .rev()
        .find(|typed| typed.start == start && typed.end == end)
        .map(|typed| typed.ty.clone())
}

fn pipeline_completion_insert(name: &str, params: &[(String, SparType)], snippets: bool) -> String {
    if params.is_empty() {
        return format!("{name}()");
    }
    if !snippets {
        return format!("{name}()");
    }
    let arguments = params
        .iter()
        .enumerate()
        .map(|(index, (param, _))| format!("${{{}:{}}}", index + 1, param))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{name}({arguments})")
}

/// Completion immediately after a structured-value pipe. `Some` means the
/// cursor is in a `|>` stage position; an empty vector deliberately suppresses
/// unrelated expression completion when no callable accepts the input type.
fn structured_pipe_contextual_diagnostic(
    state: &DocumentState,
    error: &SparError,
) -> Option<String> {
    // An imported file's offsets mean nothing in the open document.
    if diagnostics::error_span(error).file != 0 {
        return None;
    }
    let raw = diagnostics::error_message(error);
    let stage = raw
        .strip_prefix("structured pipe stage '")?
        .split_once('\'')?
        .0;
    let symbols = state.effective_symbols()?;
    let span = diagnostics::error_span(error);
    let statement_start = structured_pipe_statement_start(&state.source, span.start);
    let statement_end = state.source[statement_start..]
        .find(';')
        .map(|relative| statement_start + relative)
        .unwrap_or(state.source.len());
    let statement = &state.source[statement_start..statement_end];
    let pipes = top_level_structured_pipes(statement);

    let mut input_type = None;
    for (index, pipe) in pipes.iter().enumerate() {
        let stage_start = pipe + pipe_operator_width(statement, *pipe);
        let stage_end = pipes.get(index + 1).copied().unwrap_or(statement.len());
        let stage_text = &statement[stage_start..stage_end];
        if pipeline_stage_name(stage_text) == Some(stage) {
            input_type = infer_pipeline_prefix_type(
                &statement[..*pipe],
                &state.source,
                statement_start,
                symbols,
            );
            break;
        }
    }
    let input_type = input_type?;
    if symbols.overloads.contains_key(stage) { return None; }
    let expected = if let Some(entry) = symbols
        .functions
        .get(stage)
        .or_else(|| symbols.imported_functions.get(stage))
    {
        entry.params.first().map(|(_, ty)| ty.clone())
    } else {
        match symbols.globals.get(stage) {
            Some(GlobalEntry::Var {
                ty: SparType::Function { params, .. },
                ..
            }) => params.first().map(|param| param.ty.clone()),
            _ => None,
        }
    }?;

    if input_type == expected {
        return None;
    }
    Some(format!(
        "structured pipe stage '{stage}': cannot pass {} into a first parameter of type {}",
        format_spar_type(&input_type),
        format_spar_type(&expected),
    ))
}

fn structured_pipe_completion_items(
    source: &str,
    offset: usize,
    symbols: &SymbolTable,
    snippets: bool,
    map: Option<&spar::typechecker::TypeMap>,
) -> Option<Vec<CompletionItem>> {
    // The cursor can sit between the two bars of `||`; the prefix alone
    // would misread its first bar as a value pipe.
    if offset > 0
        && source.as_bytes().get(offset - 1) == Some(&b'|')
        && source.as_bytes().get(offset) == Some(&b'|')
    {
        return None;
    }
    let statement_start = structured_pipe_statement_start(source, offset);
    let prefix = source.get(statement_start..offset.min(source.len()))?;
    let pipes = top_level_structured_pipes(prefix);
    let current_pipe = *pipes.last()?;
    let stage_prefix = prefix[current_pipe + pipe_operator_width(prefix, current_pipe)..].trim();
    if !stage_prefix
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == ':')
    {
        return None;
    }
    let pipeline_prefix = &prefix[..current_pipe];
    let input_type = map
        .and_then(|map| compiler_type_of_pipeline_prefix(pipeline_prefix, statement_start, map))
        .or_else(|| {
            infer_pipeline_prefix_type(pipeline_prefix, source, statement_start, symbols)
        })?;

    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (name, entry) in symbols
        .functions
        .iter()
        .chain(symbols.imported_functions.iter())
    {
        if !name.starts_with(stage_prefix)
            || seen.contains(name)
            || is_internal_dependency_name(name)
        {
            continue;
        }
        let mut applicable = std::iter::once(entry)
            .chain(symbols.overloads.get(name).into_iter().flatten())
            .filter_map(|entry| pipeline_function_result(entry, &input_type));
        let Some((remaining, output)) = applicable.next() else {
            continue;
        };
        let ambiguous = applicable.next().is_some();
        seen.insert(name.clone());
        let detail = if ambiguous { format!("{name} (multiple applicable overloads)") } else { format!(
            "{} | {}({}) -> {}",
            format_spar_type(&input_type),
            name,
            remaining
                .iter()
                .map(|(param, ty)| format!("{param}: {}", format_spar_type(ty)))
                .collect::<Vec<_>>()
                .join(", "),
            format_spar_type(&output)
        ) };
        items.push(CompletionItem {
            label: name.clone(),
            kind: Some(CompletionItemKind::FUNCTION),
            detail: Some(detail),
            insert_text: Some(if ambiguous { name.clone() } else { pipeline_completion_insert(name, &remaining, snippets) }),
            insert_text_format: Some(if snippets && !ambiguous {
                InsertTextFormat::SNIPPET
            } else {
                InsertTextFormat::PLAIN_TEXT
            }),
            sort_text: Some(format!(
                "{}_0_{name}",
                u8::from(
                    entry
                        .params
                        .first()
                        .is_some_and(|(_, ty)| ty != &input_type)
                )
            )),
            ..Default::default()
        });
    }

    for (name, entry) in &symbols.globals {
        if !name.starts_with(stage_prefix)
            || seen.contains(name)
            || is_internal_dependency_name(name)
        {
            continue;
        }
        let GlobalEntry::Var { ty, .. } = entry else {
            continue;
        };
        let Some((remaining, output)) = pipeline_callable_result(ty, &input_type) else {
            continue;
        };
        seen.insert(name.clone());
        let params = remaining
            .into_iter()
            .enumerate()
            .map(|(index, ty)| (format!("arg{}", index + 1), ty))
            .collect::<Vec<_>>();
        items.push(CompletionItem {
            label: name.clone(),
            kind: Some(CompletionItemKind::FUNCTION),
            detail: Some(format!(
                "{} | {}(...) -> {}",
                format_spar_type(&input_type),
                name,
                format_spar_type(&output)
            )),
            insert_text: Some(pipeline_completion_insert(name, &params, snippets)),
            insert_text_format: Some(if snippets {
                InsertTextFormat::SNIPPET
            } else {
                InsertTextFormat::PLAIN_TEXT
            }),
            sort_text: Some(format!(
                "{}_1_{name}",
                u8::from(matches!(ty, SparType::Function { params, .. } if params.first().is_some_and(|param| param.ty != input_type)))
            )),
            ..Default::default()
        });
    }
    items.sort_by(|a, b| {
        a.sort_text
            .cmp(&b.sort_text)
            .then_with(|| a.label.cmp(&b.label))
    });
    Some(items)
}

fn top_level_start(item: &TopLevelItem) -> usize {
    match item {
        TopLevelItem::Import(d) => d.span.start,
        TopLevelItem::Var(d) => d.span.start,
        TopLevelItem::Dynamic(d) => d.span.start,
        TopLevelItem::Struct(d) => d.span.start,
        TopLevelItem::Trait(d) => d.span.start,
        TopLevelItem::Impl(d) => d.span.start,
        TopLevelItem::Function(d) => d.span.start,
        TopLevelItem::Schema(d) => d.span.start,
        TopLevelItem::Type(d) => d.span.start,
        TopLevelItem::SchemaFrom(d) => d.span.start,
        TopLevelItem::Enum(d) => d.span.start,
        TopLevelItem::FunctionGroup(d) => d.span.start,
        TopLevelItem::Task(d) => d.span.start,
        TopLevelItem::Statement(statement) => match statement {
            FuncStmt::LocalVar(d) => d.span.start,
            FuncStmt::TupleBinding { span, .. } => span.start,
            FuncStmt::Assignment { span, .. }
            | FuncStmt::FieldAssignment { span, .. }
            | FuncStmt::Expression(_, span)
            | FuncStmt::Return(_, span)
            | FuncStmt::Break(span)
            | FuncStmt::Continue(span) => span.start,
            FuncStmt::If(d) => d.span.start,
            FuncStmt::For(d) => d.span.start,
            FuncStmt::While(d) => d.span.start,
            FuncStmt::Try(d) => d.span.start,
        },
    }
}

fn task_at_offset<'a>(
    program: &'a Program,
    source: &str,
    offset: usize,
) -> Option<(&'a spar::ast::TaskDecl, usize, usize)> {
    program.items.iter().enumerate().find_map(|(index, item)| {
        let TopLevelItem::Task(task) = item else {
            return None;
        };
        let (body_start, body_end) = task_body_bounds(program, source, index, task)?;
        (body_start <= offset && offset <= body_end).then_some((
            task.as_ref(),
            body_start,
            body_end,
        ))
    })
}

fn task_body_bounds(
    program: &Program,
    source: &str,
    index: usize,
    task: &spar::ast::TaskDecl,
) -> Option<(usize, usize)> {
    let next_start = program
        .items
        .get(index + 1)
        .map(top_level_start)
        .unwrap_or(source.len());
    let tokens = Lexer::new(source).tokenize().ok()?;
    let mut paren_depth = 0u32;
    let mut brace_depth = 0u32;
    let mut body_start = None;
    for token in tokens
        .into_iter()
        .filter(|token| token.span.start >= task.name_span.end && token.span.start < next_start)
    {
        if body_start.is_none() {
            match token.token {
                spar::Token::LParen => paren_depth += 1,
                spar::Token::RParen => paren_depth = paren_depth.saturating_sub(1),
                spar::Token::LBrace if paren_depth == 0 => {
                    body_start = Some(token.span.end);
                    brace_depth = 1;
                }
                _ => {}
            }
            continue;
        }
        match token.token {
            spar::Token::LBrace => brace_depth += 1,
            spar::Token::RBrace => {
                brace_depth = brace_depth.saturating_sub(1);
                if brace_depth == 0 {
                    return Some((body_start?, token.span.start));
                }
            }
            _ => {}
        }
    }
    None
}

fn offset_in_expr(expr: &spar::ast::Expr, offset: usize) -> bool {
    !matches!(expr, spar::ast::Expr::Literal(_))
        && expr_span(expr).start <= offset
        && offset <= expr_span(expr).end
}

fn task_interpolation_at_offset(
    task: &spar::ast::TaskDecl,
    offset: usize,
) -> Option<&spar::ast::Expr> {
    task.run_blocks.iter().find_map(|block| match &block.body {
        spar::ast::RunBody::Bash(commands) => commands.iter().find_map(|command| {
            command.parts.iter().find_map(|part| match part {
                spar::ast::ShellTemplatePart::Expr(expr) if offset_in_expr(expr, offset) => {
                    Some(expr)
                }
                _ => None,
            })
        }),
        spar::ast::RunBody::Native(shell) => native_interpolation_at_offset(shell, offset),
    })
}

/// The `${...}` expression under `offset` inside a native shell body: command
/// words in flattened `steps`, plus command-only expression statements
/// (nested shells recurse).
fn native_interpolation_at_offset(
    shell: &spar::ast::ShellExpr,
    offset: usize,
) -> Option<&spar::ast::Expr> {
    use spar::ast::{ShellStep, Statement};
    shell
        .steps
        .iter()
        .find_map(|(_, step)| match step {
            ShellStep::Command(command) => interpolation_in_command(command, offset),
            ShellStep::Pipeline(commands) => commands
                .iter()
                .find_map(|command| interpolation_in_command(command, offset)),
            ShellStep::MixedPipeline(pipeline) => pipeline
                .input
                .iter()
                .chain(pipeline.output.iter())
                .find_map(|command| interpolation_in_command(command, offset)),
        })
        .or_else(|| {
            shell
                .statements
                .iter()
                .find_map(|statement| match statement {
                    Statement::Expression(spar::ast::Expr::Shell(inner), _) => {
                        native_interpolation_at_offset(inner, offset)
                    }
                    _ => None,
                })
        })
}

fn interpolation_in_command(
    command: &spar::ast::ShellCommandExpr,
    offset: usize,
) -> Option<&spar::ast::Expr> {
    std::iter::once(&command.program)
        .chain(command.environment.iter().map(|entry| &entry.value))
        .chain(command.args.iter())
        .find_map(|word| {
            word.parts.iter().find_map(|part| match part {
                spar::ast::ShellWordPart::Expr(expr) if offset_in_expr(expr, offset) => Some(expr),
                _ => None,
            })
        })
}

fn task_param_items(params: &[(String, String)]) -> Vec<CompletionItem> {
    params
        .iter()
        .map(|(name, ty)| CompletionItem {
            label: name.clone(),
            kind: Some(CompletionItemKind::VALUE),
            detail: Some(ty.clone()),
            ..Default::default()
        })
        .collect()
}

/// True when the cursor sits inside an unclosed `${...` interpolation.
fn in_open_interpolation(source: &str, offset: usize) -> bool {
    source
        .get(..offset)
        .and_then(|before| {
            before
                .rfind("${")
                .map(|start| !before[start..].contains('}'))
        })
        .unwrap_or(false)
}

fn task_body_items(scope: &crate::task_context::TaskScope) -> Vec<CompletionItem> {
    let fields = [
        (
            "description",
            "Human-readable task description",
            "description: \"$1\";",
        ),
        (
            "default",
            "Run when no task name is supplied",
            "default: ${1|true,false|};",
        ),
        (
            "quiet",
            "Command echoing (quiet by default; set false to show commands)",
            "quiet: ${1|true,false|};",
        ),
        (
            "private",
            "Hide the task from public listings",
            "private: ${1|true,false|};",
        ),
        ("group", "Group shown in task listings", "group: \"$1\";"),
        (
            "confirm",
            "Confirmation prompt before running",
            "confirm: \"$1\";",
        ),
        ("dependsOn", "Tasks that must run first", "dependsOn: [$1];"),
        (
            "env",
            "Environment variables for commands",
            "env: {\n\t$0\n};",
        ),
        ("cwd", "Working directory for commands", "cwd: \"$1\";"),
    ];
    let mut items: Vec<CompletionItem> = fields
        .into_iter()
        .filter(|(name, _, _)| !scope.present_fields.iter().any(|present| present == name))
        .map(|(label, detail, insert_text)| CompletionItem {
            label: label.to_string(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(detail.to_string()),
            insert_text: Some(insert_text.to_string()),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            ..Default::default()
        })
        .collect();

    // One `run` block per OS slot, whichever shell it uses.
    let slot_free =
        |os: Option<&str>| !scope.used_os_slots.iter().any(|used| used.as_deref() == os);
    let mut run_snippets: Vec<(&str, &str, &str)> = Vec::new();
    if slot_free(None) {
        run_snippets.push(("run", "Spar shell commands, any OS", "run {\n\t$0\n};"));
        run_snippets.push(("run bash", "Bash commands, any OS", "run bash {\n\t$0\n};"));
    }
    for os in ["linux", "macos", "windows"] {
        if slot_free(Some(os)) {
            run_snippets.push((
                match os {
                    "linux" => "run linux",
                    "macos" => "run macos",
                    _ => "run windows",
                },
                "Spar shell commands, this OS only",
                match os {
                    "linux" => "run linux {\n\t$0\n};",
                    "macos" => "run macos {\n\t$0\n};",
                    _ => "run windows {\n\t$0\n};",
                },
            ));
            run_snippets.push((
                match os {
                    "linux" => "run bash linux",
                    "macos" => "run bash macos",
                    _ => "run bash windows",
                },
                "Bash commands, this OS only",
                match os {
                    "linux" => "run bash linux {\n\t$0\n};",
                    "macos" => "run bash macos {\n\t$0\n};",
                    _ => "run bash windows {\n\t$0\n};",
                },
            ));
        }
    }
    items.extend(
        run_snippets
            .into_iter()
            .map(|(label, detail, insert_text)| CompletionItem {
                label: label.to_string(),
                kind: Some(CompletionItemKind::SNIPPET),
                detail: Some(detail.to_string()),
                insert_text: Some(insert_text.to_string()),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            }),
    );
    items
}

fn run_header_items(
    shell_seen: bool,
    os_seen: bool,
    used_os_slots: &[Option<String>],
) -> Vec<CompletionItem> {
    if os_seen {
        return Vec::new();
    }
    let mut items = Vec::new();
    if !shell_seen {
        for (word, detail) in [
            ("spar", "Native Spar shell language (default)"),
            ("bash", "Raw bash, run with bash -c"),
        ] {
            items.push(CompletionItem {
                label: word.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                detail: Some(detail.to_string()),
                ..Default::default()
            });
        }
    }
    for os in ["linux", "macos", "windows"] {
        if used_os_slots.iter().any(|used| used.as_deref() == Some(os)) {
            continue;
        }
        items.push(CompletionItem {
            label: os.to_string(),
            kind: Some(CompletionItemKind::ENUM_MEMBER),
            detail: Some("Only run on this operating system".to_string()),
            ..Default::default()
        });
    }
    items
}

fn task_field_value_items(field: &str) -> Vec<CompletionItem> {
    match field {
        "quiet" | "default" | "private" => ["true", "false"]
            .into_iter()
            .map(|value| CompletionItem {
                label: value.to_string(),
                kind: Some(CompletionItemKind::VALUE),
                ..Default::default()
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn task_dependency_items(symbols: Option<&SymbolTable>, current: &str) -> Vec<CompletionItem> {
    symbols
        .map(|symbols| {
            symbols
                .tasks
                .keys()
                .filter(|name| name.as_str() != current)
                .map(|name| CompletionItem {
                    label: name.clone(),
                    kind: Some(CompletionItemKind::REFERENCE),
                    detail: Some("task dependency".to_string()),
                    ..Default::default()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Completion inside a `task` declaration. Works from the text before the
/// cursor alone (see `task_context`), so it keeps working while the file
/// doesn't parse; `symbols` only supplies the task names for `dependsOn`.
/// `None` means "not a task-specific position" — callers fall through to the
/// general completion path.
fn task_completion_items(
    source: &str,
    symbols: Option<&SymbolTable>,
    offset: usize,
) -> Option<Vec<CompletionItem>> {
    use crate::task_context::{task_context, TaskContext};
    let scope = task_context(source, offset)?;
    match &scope.context {
        TaskContext::Params => None,
        TaskContext::Body => Some(task_body_items(&scope)),
        TaskContext::FieldValue(field) => Some(task_field_value_items(field)),
        TaskContext::DependsOn => Some(task_dependency_items(symbols, &scope.name)),
        TaskContext::RunHeader {
            shell_seen,
            os_seen,
        } => Some(run_header_items(
            *shell_seen,
            *os_seen,
            &scope.used_os_slots,
        )),
        TaskContext::RunBody(shell) => {
            if in_open_interpolation(source, offset) {
                // A native body's `${expr}` takes any Spar expression (its own
                // locals, globals, functions): fall through to the general
                // expression completion, where the task's parameters are
                // added by `run_interpolation_params`. A raw bash body only
                // binds the task's parameters.
                if *shell != spar::ast::RunShell::Bash && symbols.is_some() {
                    None
                } else {
                    Some(task_param_items(&scope.params))
                }
            } else if *shell == spar::ast::RunShell::Bash {
                // Raw bash: nothing of ours to offer, and the generic Spar
                // completions would only be noise.
                Some(Vec::new())
            } else {
                None
            }
        }
    }
}

/// The enclosing task's parameters, when the cursor is inside an open `${...`
/// in one of its run bodies.
fn run_interpolation_params(source: &str, offset: usize) -> Vec<CompletionItem> {
    use crate::task_context::{task_context, TaskContext};
    match task_context(source, offset) {
        Some(scope)
            if matches!(scope.context, TaskContext::RunBody(shell) if shell != spar::ast::RunShell::Bash)
                && in_open_interpolation(source, offset) =>
        {
            task_param_items(&scope.params)
                .into_iter()
                .map(|item| with_tier(item, 0))
                .collect()
        }
        _ => Vec::new(),
    }
}

fn member_completion_items(
    source: &str,
    offset: usize,
    symbols: &SymbolTable,
) -> Option<Vec<CompletionItem>> {
    spar::intel::member::declaration_members(source, offset, symbols)
        .map(|items| items.into_iter().map(completion_item_from_intel).collect())
}

fn native_function_hover_at(
    source: &str,
    offset: usize,
    word: &str,
    symbols: &SymbolTable,
) -> Option<String> {
    if word.is_empty() || offset > source.len() {
        return None;
    }
    let bytes = source.as_bytes();
    let mut start = offset;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if !source.get(start..)?.starts_with(word) {
        return None;
    }
    let module_end = if start > 0 && bytes[start - 1] == b'.' {
        start - 1
    } else if start >= 2 && &bytes[start - 2..start] == b"::" {
        start - 2
    } else {
        return None;
    };
    let mut module_start = module_end;
    while module_start > 0
        && (bytes[module_start - 1].is_ascii_alphanumeric() || bytes[module_start - 1] == b'_')
    {
        module_start -= 1;
    }
    let module = source.get(module_start..module_end)?;
    let signature = symbols
        .natives
        .get(&(module.to_string(), word.to_string()))?;
    if signature.private {
        return None;
    }
    let params = signature
        .params
        .iter()
        .map(|(name, ty)| format!("{name}: {}", format_spar_type(ty)))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "```spar\n{module}.{word}({params}) -> {}\n```",
        format_spar_type(&signature.ret)
    ))
}

fn type_keyword_items() -> Vec<CompletionItem> {
    spar::intel::scope::TYPE_KEYWORDS
        .iter()
        .map(|kw| CompletionItem {
            label: kw.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            documentation: builtin_type_doc(kw).map(|doc| {
                Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: doc.to_string(),
                })
            }),
            ..Default::default()
        })
        .collect()
}

fn named_type_items(symbols: &SymbolTable) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for path in symbols.structs.keys().filter(|path| path.len() == 1) {
        let name = &path[0];
        if !is_internal_dependency_name(name) {
            items.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::STRUCT),
                detail: Some("struct".into()),
                ..Default::default()
            });
        }
    }
    for (name, kind, detail) in symbols
        .types
        .keys()
        .map(|name| (name, CompletionItemKind::CLASS, "type"))
        .chain(symbols.enums.keys().map(|name| (name, CompletionItemKind::ENUM, "enum")))
        .chain(symbols.traits.keys().map(|name| (name, CompletionItemKind::INTERFACE, "trait")))
    {
        if !is_internal_dependency_name(name) {
            items.push(CompletionItem {
                label: name.clone(),
                kind: Some(kind),
                detail: Some(detail.into()),
                ..Default::default()
            });
        }
    }
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items.dedup_by(|a, b| a.label == b.label);
    items
}

fn type_completion_items(symbols: &SymbolTable) -> Vec<CompletionItem> {
    let mut items = named_type_items(symbols);
    items.extend(type_keyword_items());
    items
}

#[cfg(test)]
mod type_completion_regression_tests {
    use super::*;

    #[test]
    fn declaration_type_completion_includes_user_types_and_traits() {
        let source = "trait Divider { fn divide(self) -> int; }; struct Tester { name: string; }; enum Mode { Fast, Slow };";
        let state = SparLanguageServer::analyze(source, std::path::Path::new("/workspace"));
        let symbols = state.effective_symbols().expect("symbols");
        let items = type_completion_items(symbols);
        for (label, kind) in [
            ("Tester", CompletionItemKind::STRUCT),
            ("Mode", CompletionItemKind::ENUM),
            ("Divider", CompletionItemKind::INTERFACE),
            ("string", CompletionItemKind::KEYWORD),
        ] {
            assert!(items.iter().any(|item| item.label == label && item.kind == Some(kind)), "missing {label}");
        }
        assert!(items.iter().any(|item| item.label == "Map" && item.documentation.is_some()));
    }
}

fn constructor_completion_items(
    symbols: &SymbolTable,
    index: &WorkspaceIndex,
    uri: &Url,
    state: &DocumentState,
    snippets: bool,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for path in symbols.structs.keys() {
        if path.len() != 1 {
            continue;
        }
        let owner = &path[0];
        if is_internal_dependency_name(owner) || !seen.insert(owner.clone()) {
            continue;
        }
        let Some(signature) = constructor_signature_for_visible_owner(state, index, uri, owner) else {
            continue;
        };
        items.push(constructor_completion_item(owner, &signature, snippets));
    }
    items
}

fn constructor_completion_item(
    label: &str,
    signature: &CallableSignature,
    snippets: bool,
) -> CompletionItem {
    let (insert_text, insert_text_format) = if snippets {
        let required = signature.params.iter()
            .filter(|param| !param.has_default)
            .enumerate()
            .map(|(position, param)| format!("{}: ${{{}}}", param.name, position + 1))
            .collect::<Vec<_>>()
            .join(", ");
        (Some(format!("{label}({required})")), Some(InsertTextFormat::SNIPPET))
    } else {
        (Some(label.to_string()), Some(InsertTextFormat::PLAIN_TEXT))
    };
    CompletionItem {
            label: label.to_string(),
            kind: Some(CompletionItemKind::CONSTRUCTOR),
            detail: Some(signature.label()),
            insert_text,
            insert_text_format,
            sort_text: Some(format!("1_constructor_{label}")),
            ..Default::default()
    }
}

fn builtin_items() -> Vec<CompletionItem> {
    spar::intel::scope::BUILTIN_FUNCTIONS
        .iter()
        .map(|(name, sig)| CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::FUNCTION),
            detail: Some(sig.to_string()),
            ..Default::default()
        })
        .collect()
}

fn add_indexed_docs(items: &mut [CompletionItem], index: &WorkspaceIndex, uri: &Url) {
    for item in items {
        if item.documentation.is_some()
            || item
                .sort_text
                .as_deref()
                .is_some_and(|tier| tier.starts_with("0_"))
        {
            continue;
        }
        let Some(symbol) = index.symbols_for_uri(uri).iter().find(|symbol| {
            symbol.name == item.label
                && match item.kind {
                    Some(CompletionItemKind::FUNCTION) => matches!(
                        symbol.kind,
                        IndexedSymbolKind::Function
                            | IndexedSymbolKind::Callable
                            | IndexedSymbolKind::FunctionGroupMember
                    ),
                    Some(CompletionItemKind::VARIABLE) => {
                        symbol.kind == IndexedSymbolKind::Variable
                    }
                    Some(CompletionItemKind::MODULE | CompletionItemKind::STRUCT) => {
                        symbol.kind == IndexedSymbolKind::Struct
                    }
                    Some(CompletionItemKind::CLASS) => symbol.kind == IndexedSymbolKind::Type,
                    Some(CompletionItemKind::ENUM) => symbol.kind == IndexedSymbolKind::Enum,
                    _ => false,
                }
        }) else {
            continue;
        };
        item.documentation = symbol.documentation.clone().map(Documentation::String);
    }
}

fn function_completion_items(
    functions: &HashMap<String, FunctionEntry>,
    snippets: bool,
) -> Vec<CompletionItem> {
    functions
        .iter()
        .filter(|(name, _)| !is_internal_dependency_name(name))
        .map(|(name, entry)| {
            let param_list = entry
                .params
                .iter()
                .map(|(pname, pty)| format!("{}: {}", pname, format_spar_type(pty)))
                .collect::<Vec<_>>()
                .join(", ");
            let required = entry
                .params
                .iter()
                .filter(|(param, _)| !entry.default_params.contains(param))
                .collect::<Vec<_>>();
            let (insert_text, insert_text_format) = if snippets {
                let args = required
                    .iter()
                    .enumerate()
                    .map(|(index, (param, _))| format!("{}: ${{{}}}", param, index + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    Some(format!("{}({})", name, args)),
                    Some(InsertTextFormat::SNIPPET),
                )
            } else {
                (Some(name.clone()), Some(InsertTextFormat::PLAIN_TEXT))
            };
            CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some(format!(
                    "({}) -> {}",
                    param_list,
                    format_spar_type(&entry.ret)
                )),
                insert_text,
                insert_text_format,
                ..Default::default()
            }
        })
        .collect()
}

/// `Devices::` and `EdgeInsect::` completions — enum variant access and
/// function-group member access are both `::`-namespaced in Spar (see
/// `Devices::Android`, `EdgeInsect::only()`), never `.`, so this lives
/// alongside `struct_field_completions` rather than `member_completion_items`.
fn enum_or_group_path_completions(
    symbols: &SymbolTable,
    name: &str,
) -> Option<Vec<CompletionItem>> {
    if let Some(entry) = symbols.enums.get(name) {
        return Some(
            entry
                .variants
                .iter()
                .map(|variant| CompletionItem {
                    label: variant.clone(),
                    kind: Some(CompletionItemKind::ENUM_MEMBER),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if let Some(group) = symbols.function_groups.get(name) {
        return Some(function_completion_items(&group.functions, false));
    }
    None
}

/// At a named argument value, offer concrete values when its type is known.
/// Other types keep the ordinary expression completion path.
fn expected_argument_value_items(
    expected: &str,
    symbols: &SymbolTable,
    locals: &[ScopeName],
    snippets: bool,
) -> Option<Vec<CompletionItem>> {
    let mut items = if expected == "bool" {
        value_items(&["true", "false"])
    } else {
        let entry = symbols.enums.get(expected)?;
        entry
            .variants
            .iter()
            .map(|variant| {
                let fields = entry
                    .variant_fields
                    .get(variant)
                    .filter(|fields| !fields.is_empty());
                CompletionItem {
                    label: format!("{expected}::{variant}"),
                    kind: Some(CompletionItemKind::ENUM_MEMBER),
                    detail: fields.map(|fields| {
                        let fields = fields
                            .iter()
                            .map(|(name, ty)| format!("{name}: {}", format_spar_type(ty)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("({fields})")
                    }),
                    filter_text: Some(variant.clone()),
                    insert_text: fields.map(|fields| {
                        if snippets {
                            let arguments = fields
                                .iter()
                                .enumerate()
                                .map(|(index, (name, _))| format!("{name}: ${}", index + 1))
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("{expected}::{variant}({arguments})")
                        } else {
                            format!("{expected}::{variant}")
                        }
                    }),
                    insert_text_format: if fields.is_some() && snippets {
                        Some(InsertTextFormat::SNIPPET)
                    } else {
                        None
                    },
                    ..Default::default()
                }
            })
            .collect()
    };
    items.extend(
        scope_completion_items(locals)
            .into_iter()
            .filter(|item| item.detail.as_deref() == Some(expected))
            .map(|mut item| {
                item.sort_text = Some(format!("1_{}", item.label));
                item
            }),
    );
    items.extend(symbols.globals.iter().filter_map(|(name, entry)| {
        if is_internal_dependency_name(name) {
            return None;
        }
        let GlobalEntry::Var { ty, .. } = entry else {
            return None;
        };
        (format_spar_type(ty) == expected).then(|| CompletionItem {
            label: name.clone(),
            kind: Some(CompletionItemKind::VARIABLE),
            detail: Some(expected.to_string()),
            sort_text: Some(format!("2_{name}")),
            ..Default::default()
        })
    }));
    for item in &mut items {
        if item.sort_text.is_none() {
            item.sort_text = Some(format!("0_{}", item.label));
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.label.clone()));
    Some(items)
}

#[cfg(test)]
mod completion_quality_tests {
    include!("completion_quality_tests.rs");
}

fn struct_field_completions(
    symbols: &SymbolTable,
    path: &[String],
    struct_entry: &StructEntry,
    include_private: bool,
) -> Vec<CompletionItem> {
    struct_entry
        .fields
        .iter()
        .filter(|(_, entry)| include_private || !entry.is_private)
        .map(|(name, entry)| {
            if entry.ty == Some(SparType::InlineRecord) {
                CompletionItem {
                    label: name.clone(),
                    kind: Some(CompletionItemKind::MODULE),
                    detail: Some("Record".to_string()),
                    insert_text: Some(format!("{}::", name)),
                    ..Default::default()
                }
            } else {
                CompletionItem {
                    label: name.clone(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(
                        entry
                            .ty
                            .as_ref()
                            .map(format_spar_type)
                            .unwrap_or_else(|| resolve_field_type_display(symbols, path, name)),
                    ),
                    ..Default::default()
                }
            }
        })
        .collect()
}
