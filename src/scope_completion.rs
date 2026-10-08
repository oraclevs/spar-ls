// ── Local-scope completion (names come from spar::intel::chain) ─────────────

fn with_tier(mut item: CompletionItem, tier: u8) -> CompletionItem {
    item.sort_text = Some(format!("{tier}_{}", item.label));
    item
}

fn scope_completion_items(names: &[ScopeName]) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    names
        .iter()
        .rev() // innermost declaration wins on shadowing
        .filter(|scope| seen.insert(scope.name.clone()))
        .map(|scope| {
            with_tier(
                CompletionItem {
                    label: scope.name.clone(),
                    kind: Some(CompletionItemKind::VARIABLE),
                    detail: scope.ty.clone(),
                    label_details: Some(CompletionItemLabelDetails {
                        detail: None,
                        description: Some(match scope.kind {
                            ScopeNameKind::Parameter => "parameter".to_string(),
                            ScopeNameKind::Variable => "local".to_string(),
                        }),
                    }),
                    ..Default::default()
                },
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod removed_section_tests {
    use super::*;

    #[test]
    fn removed_section_keyword_is_not_a_scope_type() {
        let token = spar::token::Token::TypeSection;
        let tokens = vec![&token];
        let mut index = 0usize;
        assert_eq!(parse_type_tokens(&tokens, &mut index), None);
    }
}
