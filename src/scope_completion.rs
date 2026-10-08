// ── Local-scope completion (names come from spar::intel::chain) ─────────────

fn with_tier(mut item: CompletionItem, tier: u8) -> CompletionItem {
    item.sort_text = Some(format!("{tier}_{}", item.label));
    item
}

fn scope_completion_items(names: &[ScopeName]) -> Vec<CompletionItem> {
    spar::intel::scope::local_items(names)
        .into_iter()
        .map(|item| CompletionItem {
            label: item.label,
            kind: Some(CompletionItemKind::VARIABLE),
            detail: item.detail,
            label_details: Some(CompletionItemLabelDetails {
                detail: None,
                description: Some(match item.kind {
                    spar::intel::IntelKind::Parameter => "parameter".to_string(),
                    _ => "local".to_string(),
                }),
            }),
            sort_text: item.sort_text,
            ..Default::default()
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
