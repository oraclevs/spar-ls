use spar::{Span, SparError};
use tower_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString, Position, Range};

pub fn lint_to_diagnostic(lint: &spar::lints::LintDiagnostic, source: &str) -> Diagnostic {
    let start = lint.span.start.min(source.len());
    let end = lint.span.end.min(source.len());
    let range = if lint.span.file == 0 && start <= end && source.get(start..end).is_some() {
        Range {
            start: super::byte_offset_to_lsp_position(source, start),
            end: super::byte_offset_to_lsp_position(
                source,
                end.max(start + usize::from(start < source.len())),
            ),
        }
    } else {
        Range {
            start: Position::new(0, 0),
            end: Position::new(0, 1),
        }
    };
    let origin = if lint.span.file != 0 {
        spar::source_map::lookup(lint.span.file)
            .map(|file| format!("{}:{}:{}: ", file.path, lint.span.line, lint.span.col))
            .unwrap_or_else(|| format!("{}:{}: ", lint.span.line, lint.span.col))
    } else {
        String::new()
    };
    Diagnostic {
        range,
        severity: Some(if lint.is_error() {
            DiagnosticSeverity::ERROR
        } else {
            DiagnosticSeverity::WARNING
        }),
        code: Some(NumberOrString::String(lint.code.to_owned())),
        source: Some("spar lint".into()),
        message: format!(
            "{origin}{}\n{}\nHelp: {}",
            lint.message, lint.explanation, lint.help
        ),
        ..Default::default()
    }
}

pub fn error_span(error: &SparError) -> &Span {
    match error.base() {
        SparError::LexError { span, .. }
        | SparError::ParseError { span, .. }
        | SparError::ResolveError { span, .. }
        | SparError::TypeError { span, .. }
        | SparError::EvalError { span, .. }
        | SparError::SchemaError { span, .. } => span,
        SparError::Traced(_) => unreachable!("base() unwraps traced errors"),
    }
}

pub fn error_message(error: &SparError) -> &str {
    match error.base() {
        SparError::LexError { message, .. }
        | SparError::ParseError { message, .. }
        | SparError::ResolveError { message, .. }
        | SparError::TypeError { message, .. }
        | SparError::EvalError { message, .. }
        | SparError::SchemaError { message, .. } => message,
        SparError::Traced(_) => unreachable!("base() unwraps traced errors"),
    }
}

pub fn error_hint(error: &SparError) -> Option<&str> {
    match error.base() {
        SparError::ResolveError { hint, .. } | SparError::TypeError { hint, .. } => hint.as_deref(),
        _ => None,
    }
}

pub fn spar_error_to_diagnostic(error: &SparError) -> Diagnostic {
    let span = error_span(error);
    let mut text = match error_hint(error) {
        Some(hint) => format!("{}\nHint: {}", error_message(error), hint),
        None => error_message(error).to_string(),
    };
    // A span from another file has no meaning in this document: anchor it at
    // the top and say where it really is.
    let anchored;
    let span = if span.file != 0 {
        let origin = spar::source_map::lookup(span.file)
            .map(|file| format!("{}:{}:{}", file.path, span.line, span.col))
            .unwrap_or_else(|| format!("{}:{}", span.line, span.col));
        text = format!("{origin}: {text}");
        anchored = Span::new(0, 0, 1, 1);
        &anchored
    } else {
        span
    };
    let message = spar::naming::demangle(&text);
    let start = Position {
        line: span.line.saturating_sub(1),
        character: span.col.saturating_sub(1),
    };
    let end = Position {
        line: start.line,
        character: start.character + (span.end.saturating_sub(span.start) as u32).max(1),
    };
    let code = error_message(error)
        .starts_with("structured pipe")
        .then(|| NumberOrString::String("structured-pipe".to_string()));
    Diagnostic {
        range: Range { start, end },
        severity: Some(if matches!(error.base(), SparError::EvalError { .. }) {
            DiagnosticSeverity::WARNING
        } else {
            DiagnosticSeverity::ERROR
        }),
        code,
        message,
        source: Some("spar".into()),
        ..Default::default()
    }
}

pub fn naming_warning_to_diagnostic(warning: &spar::naming::NamingWarning) -> Diagnostic {
    let error = SparError::ResolveError {
        message: warning.message.clone(),
        hint: Some(warning.hint.clone()),
        span: warning.span.clone(),
    };
    let mut diagnostic = spar_error_to_diagnostic(&error);
    diagnostic.severity = Some(DiagnosticSeverity::WARNING);
    diagnostic.code = Some(NumberOrString::String("const-naming".into()));
    diagnostic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_from_imported_files_anchor_at_the_document_start_with_their_origin() {
        let id = spar::source_map::register("/tmp/ls-lib.spar", "fn a() -> int { return 1; };\n");
        let error = SparError::EvalError {
            message: "division by zero".into(),
            span: Span::new(10, 14, 3, 11).with_file(id),
        };
        let diagnostic = spar_error_to_diagnostic(&error);
        assert_eq!(diagnostic.range.start.line, 0);
        assert_eq!(diagnostic.range.start.character, 0);
        assert!(
            diagnostic.message.contains("/tmp/ls-lib.spar:3:11"),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn errors_in_the_open_document_keep_their_position() {
        let error = SparError::EvalError {
            message: "m".into(),
            span: Span::new(10, 14, 3, 11),
        };
        let diagnostic = spar_error_to_diagnostic(&error);
        assert_eq!(diagnostic.range.start.line, 2);
        assert_eq!(diagnostic.range.start.character, 10);
    }
}
