//! Completion and hover for `#[attribute]` syntax. Text-based, like task and
//! decoder positions, so it works even when the file does not parse yet.

use tower_lsp::lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, ParameterInformation, ParameterLabel,
    SignatureHelp, SignatureInformation,
};

/// Recover compiler metadata while the current attribute is incomplete.
/// The compiler still parses and resolves the rest of the document with evaluation off.
pub(crate) fn program_without_incomplete_attribute(
    source: &str,
    offset: usize,
    options: spar::CompileOptions,
) -> Option<(spar::Program, spar::attributes::AttributeRegistry)> {
    let prefix = source.get(..offset)?;
    let open = prefix.rfind("#[")?;
    if prefix[open..].contains(']') {
        return None;
    }
    let end = source[open..]
        .find(']')
        .map_or(source.len(), |index| open + index + 1);
    let mut repaired = source.to_string();
    repaired.replace_range(open..end, "");
    let mut options = options;
    options.evaluate = false;
    let mut compilation = spar::Compiler::new(options).compile(&repaired);
    let program = compilation.program.take()?;
    let registry = spar::attributes::AttributeRegistry::collect_with_imports(
        &program,
        &compilation.imports,
        Some(&repaired),
    )
    .0;
    Some((program, registry))
}

fn line_bounds(source: &str, offset: usize) -> Option<(usize, usize)> {
    let offset = offset.min(source.len());
    if !source.is_char_boundary(offset) {
        return None;
    }
    let start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |index| offset + index);
    Some((start, end))
}

/// Attribute-name completions when the cursor is inside an unclosed `#[`.
#[cfg(test)]
pub(crate) fn attribute_completion_items(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
) -> Option<Vec<CompletionItem>> {
    attribute_completion_items_with_registry(source, offset, program, None)
}

fn compiler_registry(
    source: &str,
    program: Option<&spar::Program>,
    provided: Option<&spar::attributes::AttributeRegistry>,
) -> Option<spar::attributes::AttributeRegistry> {
    provided.cloned().or_else(|| {
        Some(spar::attributes::AttributeRegistry::collect_with_source(program?, Some(source)).0)
    })
}

pub(crate) fn attribute_completion_items_with_registry(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
    provided: Option<&spar::attributes::AttributeRegistry>,
) -> Option<Vec<CompletionItem>> {
    let prefix = source.get(..offset)?;
    let (open, file) = match (prefix.rfind("#!["), prefix.rfind("#[")) {
        (Some(file), Some(regular)) if file > regular => (file, true),
        (_, Some(regular)) => (regular, false),
        (Some(file), None) => (file, true),
        (None, None) => return None,
    };
    let body = &prefix[open + if file { 3 } else { 2 }..];
    if body.contains(']') {
        return None;
    }
    if file {
        if let Some((name, rest)) = body.split_once('(') {
            let spec = spar::ast::FILE_ATTRIBUTE_SPECS
                .iter()
                .find(|spec| spec.name == name.trim())?;
            if rest.contains(')') {
                return None;
            }
            return Some(
                spec.options
                    .iter()
                    .map(|(name, ty, default)| CompletionItem {
                        label: (*name).to_string(),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(format!("{name}: {ty} = {default}")),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        return Some(
            spar::ast::FILE_ATTRIBUTE_SPECS
                .iter()
                .map(|spec| CompletionItem {
                    label: spec.name.to_string(),
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(spec.documentation.to_string()),
                    ..Default::default()
                })
                .collect(),
        );
    }
    if let Some((name, rest)) = body.split_once('(') {
        if name.trim() == "derive" && !rest.contains(')') {
            return Some(
                spar::attributes::DERIVABLE_TRAITS
                    .iter()
                    .map(|name| CompletionItem {
                        label: (*name).into(),
                        kind: Some(CompletionItemKind::CLASS),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        if name.trim() == "decorator" {
            if rest.contains(')') {
                return None;
            }
            let registry = compiler_registry(source, program, provided)?;
            if let Some((decorator_name, options)) = rest.split_once('(') {
                let spec = registry.decorators.get(decorator_name.trim())?;
                return Some(
                    spec.options
                        .iter()
                        .filter(|option| !options.contains(&format!("{}:", option.name)))
                        .map(|option| CompletionItem {
                            label: option.name.clone(),
                            kind: Some(CompletionItemKind::FIELD),
                            detail: Some(format!(
                                "{}: {}{}",
                                option.name,
                                spar::formatter::format_type(&option.ty),
                                option
                                    .default
                                    .as_ref()
                                    .map(|value| format!(
                                        " = {}",
                                        spar::formatter::format_expression(value)
                                    ))
                                    .unwrap_or_default()
                            )),
                            ..Default::default()
                        })
                        .collect(),
                );
            }
            return Some(
                registry
                    .decorators
                    .values()
                    .map(|spec| CompletionItem {
                        label: spec.name.clone(),
                        kind: Some(CompletionItemKind::FUNCTION),
                        detail: Some(spec.documentation.clone()),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        let builtin = spar::attributes::BUILTIN_ATTRIBUTE_SPECS
            .iter()
            .find(|spec| spec.name == name.trim());
        if rest.contains(')') {
            return None;
        }
        if let Some(spec) = builtin {
            if let Some((option_name, value)) = rest
                .rsplit(',')
                .next()
                .and_then(|part| part.split_once(':'))
            {
                if let Some((_, ty, _)) = spec
                    .options
                    .iter()
                    .find(|(name, _, _)| *name == option_name.trim())
                {
                    let variants: &[&str] = match *ty {
                        "OsTypes" => spar::attributes::OS_TYPES,
                        "AttributeTarget" => spar::attributes::ATTRIBUTE_TARGETS,
                        "AttributeRetention" => &["Compiler", "Runtime"],
                        _ => &[],
                    };
                    if !variants.is_empty() {
                        let qualified = value.trim_start().starts_with(&format!("{ty}::"));
                        return Some(
                            variants
                                .iter()
                                .map(|variant| CompletionItem {
                                    label: if qualified {
                                        (*variant).to_string()
                                    } else {
                                        format!("{ty}::{variant}")
                                    },
                                    kind: Some(CompletionItemKind::ENUM_MEMBER),
                                    detail: Some(format!("{ty}::{variant}")),
                                    documentation: Some(Documentation::String(match *ty {
                                        "OsTypes" => format!(
                                            "Include this declaration when the target OS is {variant}."
                                        ),
                                        "AttributeTarget" => format!(
                                            "Allow this metadata attribute on {}.",
                                            variant.to_ascii_lowercase()
                                        ),
                                        "AttributeRetention" if *variant == "Runtime" =>
                                            "Keep this attribute available for runtime discovery."
                                                .to_string(),
                                        _ => "Use this attribute during compilation only."
                                            .to_string(),
                                    })),
                                    ..Default::default()
                                })
                                .collect(),
                        );
                    }
                }
            }
            return Some(
                spec.options
                    .iter()
                    .filter(|(name, _, _)| !rest.contains(&format!("{name}:")))
                    .map(|(name, ty, required)| CompletionItem {
                        label: (*name).to_string(),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(format!("{name}: {ty} ({required})")),
                        documentation: Some(Documentation::String(spec.documentation.to_string())),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        let registry = compiler_registry(source, program, provided)?;
        let spec = registry.custom.get(name.trim())?;
        if let Some((option_name, value)) = rest
            .rsplit(',')
            .next()
            .and_then(|part| part.split_once(':'))
        {
            if let Some(spar::ast::SparType::Named(enum_name)) = spec
                .options
                .iter()
                .find(|option| option.name == option_name.trim())
                .map(|option| &option.ty)
            {
                if let Some(declaration) = program?.items.iter().find_map(|item| match item {
                    spar::ast::TopLevelItem::Enum(declaration)
                        if &declaration.name == enum_name =>
                    {
                        Some(declaration)
                    }
                    _ => None,
                }) {
                    let qualified = value.trim_start().starts_with(&format!("{enum_name}::"));
                    return Some(
                        declaration
                            .variants
                            .iter()
                            .map(|variant| CompletionItem {
                                label: if qualified {
                                    variant.name.clone()
                                } else {
                                    format!("{enum_name}::{}", variant.name)
                                },
                                kind: Some(CompletionItemKind::ENUM_MEMBER),
                                detail: Some(format!("{enum_name}::{}", variant.name)),
                                ..Default::default()
                            })
                            .collect(),
                    );
                }
            }
        }
        return Some(
            spec.options
                .iter()
                .filter(|option| !rest.contains(&format!("{}:", option.name)))
                .map(|option| CompletionItem {
                    label: option.name.clone(),
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(format!(
                        "{}: {}{}",
                        option.name,
                        spar::formatter::format_type(&option.ty),
                        option
                            .default
                            .as_ref()
                            .map(|value| format!(
                                " = {}",
                                spar::formatter::format_expression(value)
                            ))
                            .unwrap_or_default()
                    )),
                    ..Default::default()
                })
                .collect(),
        );
    }
    let mut items: Vec<_> = spar::attributes::BUILTIN_ATTRIBUTE_SPECS
        .iter()
        .map(|spec| CompletionItem {
            label: spec.name.to_string(),
            kind: Some(CompletionItemKind::PROPERTY),
            detail: Some(spec.documentation.to_string()),
            ..Default::default()
        })
        .collect();
    if let Some(program) = program {
        let registry = compiler_registry(source, Some(program), provided)?;
        items.extend(registry.custom.values().map(|spec| CompletionItem {
            label: spec.name.clone(),
            kind: Some(CompletionItemKind::PROPERTY),
            detail: Some(format!("{} attribute", spec.target.to_ascii_lowercase())),
            ..Default::default()
        }));
        items.sort_by(|a, b| a.label.cmp(&b.label));
    }
    Some(items)
}

/// Hover text when the cursor is on the name inside `#[name]`.
#[cfg(test)]
pub(crate) fn attribute_hover_at(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
) -> Option<String> {
    attribute_hover_at_with_registry(source, offset, program, None)
}

pub(crate) fn attribute_hover_at_with_registry(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
    provided: Option<&spar::attributes::AttributeRegistry>,
) -> Option<String> {
    let (start, end) = line_bounds(source, offset)?;
    let line = &source[start..end];
    let column = offset.min(source.len()) - start;
    let file = line.contains("#![");
    let marker = if file { "#![" } else { "#[" };
    let open = line[..column.min(line.len())].rfind(marker).or_else(|| {
        // Cursor exactly on the `#` or `[`.
        line.get(column.saturating_sub(1)..)
            .and_then(|_| line.find(marker))
    })?;
    let name_start = open + marker.len();
    let close = line[name_start..].find(']')? + name_start;
    if column < open || column > close {
        return None;
    }
    let name = line[name_start..close].split('(').next()?.trim();
    if !file && name == "decorator" {
        let inner_start = line[name_start..close].find('(')? + name_start + 1;
        let inner_end = line[inner_start..close]
            .find(&['(', ')', ','][..])
            .map_or(close, |index| inner_start + index);
        if (inner_start..=inner_end).contains(&column) {
            let decorator_name = line[inner_start..inner_end].trim();
            let registry = compiler_registry(source, program, provided)?;
            let spec = registry.decorators.get(decorator_name)?;
            let options = spec
                .options
                .iter()
                .map(|option| {
                    format!(
                        "{}: {}",
                        option.name,
                        spar::formatter::format_type(&option.ty)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "**`{decorator_name}({options})`** — decorator\n\n{}",
                spec.documentation
            ));
        }
    }
    if file {
        let spec = spar::ast::FILE_ATTRIBUTE_SPECS
            .iter()
            .find(|spec| spec.name == name)?;
        return Some(format!("**`#![{name}]`**\n\n{}", spec.documentation));
    }
    spar::attributes::BUILTIN_ATTRIBUTE_SPECS
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| format!("**`#[{name}]`**\n\n{}", spec.documentation))
        .or_else(|| {
            let registry = compiler_registry(source, program, provided)?;
            let spec = registry.custom.get(name)?;
            let options = spec
                .options
                .iter()
                .map(|option| {
                    format!(
                        "{}: {}",
                        option.name,
                        spar::formatter::format_type(&option.ty)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!(
                "**`#[{name}]`** — {} attribute\n\n{options}{}",
                spec.target.to_ascii_lowercase(),
                if spec.documentation.is_empty() {
                    String::new()
                } else {
                    format!("\n\n{}", spec.documentation)
                }
            ))
        })
}

#[cfg(test)]
pub(crate) fn attribute_signature_help(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
) -> Option<SignatureHelp> {
    attribute_signature_help_with_registry(source, offset, program, None)
}

pub(crate) fn attribute_signature_help_with_registry(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
    provided: Option<&spar::attributes::AttributeRegistry>,
) -> Option<SignatureHelp> {
    let (start, _) = line_bounds(source, offset)?;
    let prefix = source.get(start..offset)?;
    let open = prefix.rfind("#[")?;
    let body = &prefix[open + 2..];
    let (name, args) = body.split_once('(')?;
    if args.contains(')') {
        return None;
    }
    let registry = compiler_registry(source, program, provided)?;
    let (spec, args, signature_name) = if name.trim() == "decorator" {
        let (decorator_name, option_args) = args.split_once('(')?;
        (
            registry.decorators.get(decorator_name.trim())?,
            option_args,
            format!("decorator({}", decorator_name.trim()),
        )
    } else {
        (
            registry.custom.get(name.trim())?,
            args,
            name.trim().to_string(),
        )
    };
    let labels: Vec<_> = spec
        .options
        .iter()
        .map(|option| {
            let mut label = format!(
                "{}: {}",
                option.name,
                spar::formatter::format_type(&option.ty)
            );
            if let Some(default) = &option.default {
                label.push_str(&format!(
                    " = {}",
                    spar::formatter::format_expression(default)
                ));
            }
            label
        })
        .collect();
    let active = args
        .bytes()
        .filter(|byte| *byte == b',')
        .count()
        .min(labels.len().saturating_sub(1)) as u32;
    Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label: if name.trim() == "decorator" {
                format!("#[{}({}))]", signature_name, labels.join(", "))
            } else {
                format!("#[{}({})]", spec.name, labels.join(", "))
            },
            documentation: (!spec.documentation.is_empty())
                .then(|| Documentation::String(spec.documentation.clone())),
            parameters: Some(
                labels
                    .into_iter()
                    .map(|label| ParameterInformation {
                        label: ParameterLabel::Simple(label),
                        documentation: None,
                    })
                    .collect(),
            ),
            active_parameter: Some(active),
        }],
        active_signature: Some(0),
        active_parameter: Some(active),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_attribute_names_after_hash_bracket() {
        let source = "#[";
        let items = attribute_completion_items(source, source.len(), None).expect("items");
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "cfg",
                "attribute",
                "derive",
                "decorator",
                "constructor",
                "deprecated"
            ]
        );
    }

    #[test]
    fn completes_a_partial_name() {
        let source = "var a: int = 1;\n#[der";
        assert!(attribute_completion_items(source, source.len(), None).is_some());
    }

    #[test]
    fn no_completion_once_the_attribute_is_closed_or_absent() {
        let closed = "#[unknown] ";
        assert!(attribute_completion_items(closed, closed.len(), None).is_none());
        let plain = "var x: int = 1;";
        assert!(attribute_completion_items(plain, plain.len(), None).is_none());
    }

    #[test]
    fn removed_emit_has_no_hover() {
        let source = "#[emit]\nstruct A { x: int = 1; };\n";
        let offset = source.find("emit").unwrap() + 1;
        assert!(attribute_hover_at(source, offset, None).is_none());
    }

    #[test]
    fn no_hover_outside_an_attribute() {
        let source = "#[emit]\nstruct A { x: int = 1; };\n";
        let offset = source.find("struct").unwrap() + 1;
        assert!(attribute_hover_at(source, offset, None).is_none());
    }

    #[test]
    fn file_attribute_names_options_and_hover_come_from_compiler_metadata() {
        let source = "#![";
        let names = attribute_completion_items(source, source.len(), None).unwrap();
        assert_eq!(
            names
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            vec!["no_env", "LoadEnv"]
        );
        let source = "#![LoadEnv(";
        let options = attribute_completion_items(source, source.len(), None).unwrap();
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].label, "path");
        assert!(options[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("string = .env"));
        let source = "#![no_env]";
        assert!(
            attribute_hover_at(source, source.find("no_env").unwrap() + 1, None)
                .unwrap()
                .contains("without inherited host")
        );
    }

    #[test]
    fn cfg_options_and_os_variants_come_from_compiler_metadata() {
        let options = attribute_completion_items("#[cfg(", 6, None).unwrap();
        assert_eq!(options[0].label, "os");
        let variants = attribute_completion_items("#[cfg(os:", 9, None).unwrap();
        assert!(variants.iter().any(|item| item.label == "OsTypes::Linux"));
        assert!(variants.iter().any(|item| item.label == "OsTypes::Unix"));
        assert!(attribute_hover_at("#[cfg(os:OsTypes::Linux)]", 3, None)
            .unwrap()
            .contains("selected compilation target"));
    }

    #[test]
    fn attribute_option_values_complete_enum_variants_after_namespace() {
        let source =
            "#[attribute(target: AttributeTarget::Function, retention: AttributeRetention::";
        let items = attribute_completion_items(source, source.len(), None).unwrap();
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Compiler", "Runtime"]);
        assert!(items
            .iter()
            .all(|item| item.kind == Some(CompletionItemKind::ENUM_MEMBER)));
        assert!(items.iter().all(|item| item
            .detail
            .as_deref()
            .unwrap()
            .starts_with("AttributeRetention::")));
        assert!(items.iter().all(|item| item.documentation.is_some()));

        let source = "#[attribute(target: AttributeTarget::";
        let items = attribute_completion_items(source, source.len(), None).unwrap();
        assert!(items.iter().any(|item| item.label == "Function"));
        assert!(items.iter().any(|item| item.label == "Method"));
        assert!(!items.iter().any(|item| item.label == "target"));

        let source = "#[cfg(os: OsTypes::";
        let items = attribute_completion_items(source, source.len(), None).unwrap();
        assert!(items.iter().any(|item| item.label == "Linux"));
    }

    #[test]
    fn multiline_attribute_completes_enum_values() {
        let source = "#[attribute(\n    target: AttributeTarget::Function,\n    retention: AttributeRetention::\n)]";
        let offset = source.find("AttributeRetention::").unwrap() + "AttributeRetention::".len();
        let items = attribute_completion_items(source, offset, None).unwrap();
        assert!(items.iter().any(|item| item.label == "Runtime"));
    }

    #[test]
    fn multiline_custom_attribute_recovers_schema_and_inserts_variant_suffix() {
        let source = "enum Method { Get, Post, };\n#[attribute(target: AttributeTarget::Function)] struct Route { method: Method; };\n#[Route(\n    method: Method::\n)]\nfn ready() -> int { return 1; };";
        let offset = source.find("method: Method::").unwrap() + "method: Method::".len();
        let (program, registry) =
            program_without_incomplete_attribute(source, offset, spar::CompileOptions::default())
                .unwrap();
        let items = attribute_completion_items_with_registry(
            source,
            offset,
            Some(&program),
            Some(&registry),
        )
        .unwrap();
        assert!(items.iter().any(|item| item.label == "Post"));
        assert!(items.iter().all(|item| !item.label.starts_with("Method::")));
        assert!(items
            .iter()
            .any(|item| item.detail.as_deref() == Some("Method::Post")));
    }

    #[test]
    fn custom_option_completion_uses_compiler_schema() {
        let source = "enum Method { Get, Post, }; #[attribute(target:AttributeTarget::Function)] struct Route { path: string; method: Method = Method::Get; };";
        let program = spar::Parser::new(spar::Lexer::new(source).tokenize().unwrap())
            .parse()
            .unwrap();
        let names = attribute_completion_items("#[", 2, Some(&program)).unwrap();
        assert!(names.iter().any(|item| item.label == "Route"));
        let options = attribute_completion_items("#[Route(", 8, Some(&program)).unwrap();
        assert!(
            options
                .iter()
                .any(|item| item.label == "path"
                    && item.detail.as_deref().unwrap().contains("string"))
        );
        assert!(options.iter().any(|item| item.label == "method"
            && item.detail.as_deref().unwrap().contains("Method::Get")));
        let variants = attribute_completion_items("#[Route(method:", 15, Some(&program)).unwrap();
        assert!(variants.iter().any(|item| item.label == "Method::Post"));
        let hover = attribute_hover_at("#[Route(path:\"/\")]", 4, Some(&program)).unwrap();
        assert!(hover.contains("path: string"));
    }

    #[test]
    fn decorator_completion_uses_compiler_function_schema_without_next() {
        let declaration = "/// Adds a configurable amount.\n#[decorator] fn add(base: int = 2, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };";
        let program = spar::Parser::new(spar::Lexer::new(declaration).tokenize().unwrap())
            .parse()
            .unwrap();
        let names = attribute_completion_items("#[decorator(", 12, Some(&program)).unwrap();
        assert!(names.iter().any(|item| item.label == "add"));
        let options = attribute_completion_items("#[decorator(add(", 16, Some(&program)).unwrap();
        assert!(options.iter().any(
            |item| item.label == "base" && item.detail.as_deref().unwrap().contains("int = 2")
        ));
        assert!(!options.iter().any(|item| item.label == "next"));
        let help = attribute_signature_help("#[decorator(add(", 16, Some(&program)).unwrap();
        assert!(help.signatures[0].label.contains("base: int = 2"));
        assert!(!help.signatures[0].label.contains("next"));
        let application = "#[decorator(add(base: 4))]";
        let source = format!("{declaration}\n{application}");
        let hover = attribute_hover_at(
            &source,
            source.rfind("add(base").unwrap() + 1,
            Some(&program),
        )
        .unwrap();
        assert!(hover.contains("Adds a configurable amount."));
        let derives = attribute_completion_items("#[derive(", 9, Some(&program)).unwrap();
        assert!(derives.iter().any(|item| item.label == "Hash"));
    }

    #[test]
    fn incomplete_custom_attribute_recovers_schema_without_evaluation() {
        let source = "#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };\n#[Route(";
        let (program, registry) = program_without_incomplete_attribute(
            source,
            source.len(),
            spar::CompileOptions::default(),
        )
        .unwrap();
        let options = attribute_completion_items_with_registry(
            source,
            source.len(),
            Some(&program),
            Some(&registry),
        )
        .unwrap();
        assert!(options.iter().any(|item| item.label == "path"));
    }

    #[test]
    fn incomplete_imported_attribute_recovers_schema() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("metadata.spar"),
            "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };",
        )
        .unwrap();
        let source = "use mod metadata as m;\n#[m::Route(";
        let (program, registry) = program_without_incomplete_attribute(
            source,
            source.len(),
            spar::CompileOptions {
                base_dir: root.path().to_path_buf(),
                ..spar::CompileOptions::default()
            },
        )
        .unwrap();
        let options = attribute_completion_items_with_registry(
            source,
            source.len(),
            Some(&program),
            Some(&registry),
        )
        .unwrap();
        assert!(
            options.iter().any(|item| item.label == "path"),
            "{options:#?}"
        );
    }

    #[test]
    fn custom_attribute_hover_uses_source_docstring() {
        let source = "/// Route metadata.\n#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };\n#[Route(path:\"/\")] fn ready() -> int { return 1; };";
        let program = spar::Parser::new(spar::Lexer::new(source).tokenize().unwrap())
            .parse()
            .unwrap();
        let offset = source.rfind("Route(path").unwrap() + 2;
        assert!(attribute_hover_at(source, offset, Some(&program))
            .unwrap()
            .contains("Route metadata."));
    }

    #[test]
    fn custom_attribute_signature_help_uses_compiler_options() {
        let source = "/// Route metadata.\n#[attribute(target:AttributeTarget::Function)] struct Route { path: string; method: string = \"GET\"; };\n#[Route(path:\"/\", ";
        let (program, registry) = program_without_incomplete_attribute(
            source,
            source.len(),
            spar::CompileOptions::default(),
        )
        .unwrap();
        let help = attribute_signature_help_with_registry(
            source,
            source.len(),
            Some(&program),
            Some(&registry),
        )
        .unwrap();
        assert!(help.signatures[0].label.contains("path: string"));
        assert!(help.signatures[0]
            .label
            .contains("method: string = \"GET\""));
        assert_eq!(help.active_parameter, Some(1));
        assert!(
            matches!(&help.signatures[0].documentation, Some(Documentation::String(doc)) if doc.contains("Route metadata."))
        );
    }
}
