//! Completion and hover for `#[attribute]` syntax. Text-based, like task and
//! decoder positions, so it works even when the file does not parse yet.

use tower_lsp::lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, ParameterInformation, ParameterLabel,
    SignatureHelp, SignatureInformation,
};

/// Recover compiler metadata while the current attribute line is incomplete.
/// The compiler still parses and resolves the rest of the document with evaluation off.
pub(crate) fn program_without_incomplete_attribute(
    source: &str,
    offset: usize,
    options: spar::CompileOptions,
) -> Option<spar::Program> {
    let prefix = source.get(..offset)?;
    let open = prefix.rfind("#[")?;
    if prefix[open..].contains(']') {
        return None;
    }
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |index| offset + index);
    let mut repaired = source.to_string();
    repaired.replace_range(open..end, "");
    let mut options = options;
    options.evaluate = false;
    spar::Compiler::new(options).compile(&repaired).program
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
pub(crate) fn attribute_completion_items(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
) -> Option<Vec<CompletionItem>> {
    let (start, _) = line_bounds(source, offset)?;
    let prefix = &source[start..offset.min(source.len())];
    let (open, file) = if let Some(open) = prefix.rfind("#![") {
        (open, true)
    } else {
        (prefix.rfind("#[")?, false)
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
        let builtin = spar::attributes::BUILTIN_ATTRIBUTE_SPECS
            .iter()
            .find(|spec| spec.name == name.trim());
        if rest.contains(')') {
            return None;
        }
        if builtin.is_some_and(|spec| spec.name == "cfg") && rest.trim_start().starts_with("os:") {
            return Some(
                spar::attributes::OS_TYPES
                    .iter()
                    .map(|variant| CompletionItem {
                        label: format!("OsTypes::{variant}"),
                        kind: Some(CompletionItemKind::ENUM_MEMBER),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        if let Some(spec) = builtin {
            return Some(
                spec.options
                    .iter()
                    .map(|(name, ty, required)| CompletionItem {
                        label: (*name).to_string(),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(format!("{name}: {ty} ({required})")),
                        ..Default::default()
                    })
                    .collect(),
            );
        }
        let (registry, _) =
            spar::attributes::AttributeRegistry::collect_with_source(program?, Some(source));
        let spec = registry.custom.get(name.trim())?;
        if let Some((option_name, _)) = rest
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
                    return Some(
                        declaration
                            .variants
                            .iter()
                            .map(|variant| CompletionItem {
                                label: format!("{enum_name}::{}", variant.name),
                                kind: Some(CompletionItemKind::ENUM_MEMBER),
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
        let (registry, _) =
            spar::attributes::AttributeRegistry::collect_with_source(program, Some(source));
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
pub(crate) fn attribute_hover_at(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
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
            let (registry, _) =
                spar::attributes::AttributeRegistry::collect_with_source(program?, Some(source));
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

pub(crate) fn attribute_signature_help(
    source: &str,
    offset: usize,
    program: Option<&spar::Program>,
) -> Option<SignatureHelp> {
    let (start, _) = line_bounds(source, offset)?;
    let prefix = source.get(start..offset)?;
    let open = prefix.rfind("#[")?;
    let body = &prefix[open + 2..];
    let (name, args) = body.split_once('(')?;
    if args.contains(')') {
        return None;
    }
    let (registry, _) =
        spar::attributes::AttributeRegistry::collect_with_source(program?, Some(source));
    let spec = registry.custom.get(name.trim())?;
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
            label: format!("#[{}({})]", spec.name, labels.join(", ")),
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
        assert_eq!(labels, vec!["cfg", "attribute", "derive"]);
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
    fn incomplete_custom_attribute_recovers_schema_without_evaluation() {
        let source = "#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };\n#[Route(";
        let program = program_without_incomplete_attribute(
            source,
            source.len(),
            spar::CompileOptions::default(),
        )
        .unwrap();
        let options = attribute_completion_items(source, source.len(), Some(&program)).unwrap();
        assert!(options.iter().any(|item| item.label == "path"));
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
        let program = program_without_incomplete_attribute(
            source,
            source.len(),
            spar::CompileOptions::default(),
        )
        .unwrap();
        let help = attribute_signature_help(source, source.len(), Some(&program)).unwrap();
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
