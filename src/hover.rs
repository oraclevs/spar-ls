// ── AST hover helpers ─────────────────────────────────────────────────────────

fn expr_span(expr: &spar::ast::Expr) -> &Span {
    use spar::ast::Expr;
    match expr {
        Expr::Literal(l) => match l {
            spar::ast::Literal::Int(_)
            | spar::ast::Literal::UInt(_)
            | spar::ast::Literal::FixedInt(_, _)
            | spar::ast::Literal::FixedFloat(_)
            | spar::ast::Literal::Float(_)
            | spar::ast::Literal::Bool(_) => panic!("literal span is carried by its parent"),
        },
        Expr::String(s) => &s.span,
        Expr::NamespaceRef(n) => &n.span,
        Expr::FnCall(f) => &f.span,
        Expr::BinaryOp(b) => &b.span,
        Expr::List(_, s) | Expr::Tuple(_, s) | Expr::Grouped(_, s) | Expr::Object(_, s) => s,
        Expr::Call { span, .. }
        | Expr::Match { span, .. }
        | Expr::Closure { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Await { span, .. }
        | Expr::Comprehension { span, .. }
        | Expr::Index { span, .. }
        | Expr::TupleField { span, .. }
        | Expr::FieldAccess { span, .. }
        | Expr::MethodCall { span, .. }
        | Expr::StructuredPipe { span, .. } => span,
        Expr::Shell(shell) | Expr::ExecShell(shell) | Expr::CommandSubstitution(shell) => {
            &shell.span
        }
    }
}

/// Find the smallest spanned expression containing the cursor. Literal nodes
/// have no independent span in the AST, so their enclosing expression is used.
fn find_expression_at_offset(program: &Program, offset: usize) -> Option<&spar::ast::Expr> {
    use spar::ast::{Expr, FieldValue, ObjectItem, ReturnValue, StringPart};
    fn search(e: &Expr, off: usize) -> Option<&Expr> {
        let contains =
            !matches!(e, Expr::Literal(_)) && expr_span(e).start <= off && off <= expr_span(e).end;
        if !contains {
            return None;
        }
        let child = match e {
            Expr::BinaryOp(b) => search(&b.lhs, off).or_else(|| search(&b.rhs, off)),
            Expr::Match { scrutinee, arms, .. } => search(scrutinee, off)
                .or_else(|| arms.iter().find_map(|arm| search(&arm.body, off))),
            Expr::Unary { operand, .. }
            | Expr::Grouped(operand, _)
            | Expr::TupleField { base: operand, .. } => search(operand, off),
            Expr::Await { value, .. } => search(value, off),
            Expr::List(xs, _) | Expr::Tuple(xs, _) => xs.iter().find_map(|x| search(x, off)),
            Expr::FnCall(f) => f.args.iter().find_map(|x| search(x, off)),
            Expr::Call { args, .. } => args.iter().find_map(|x| search(&x.value, off)),
            Expr::Comprehension { source, body, .. } => {
                search(source, off).or_else(|| search(body, off))
            }
            Expr::Index { source, index, .. } => search(source, off).or_else(|| search(index, off)),
            Expr::FieldAccess { base, .. } => search(base, off),
            Expr::Closure { body, .. } => match body {
                spar::ast::ClosureBody::Expr(body) => search(body, off),
                spar::ast::ClosureBody::Block(body) => stmts(&body.stmts, off),
            },
            Expr::MethodCall { receiver, args, .. } => {
                search(receiver, off).or_else(|| args.iter().find_map(|arg| search(arg, off)))
            }
            Expr::StructuredPipe { input, stage, .. } => {
                search(input, off).or_else(|| search(stage, off))
            }
            Expr::String(s) => s.parts.iter().find_map(|p| {
                if let StringPart::Expr(x) = p {
                    search(x, off)
                } else {
                    None
                }
            }),
            Expr::Object(items, _) => items.iter().find_map(|i| match i {
                ObjectItem::Field(f) => match &f.value {
                    Some(FieldValue::Expr(x)) => search(x, off),
                    _ => None,
                },
                ObjectItem::Spread(s) => search(&s.expr, off),
            }),
            Expr::Literal(_)
            | Expr::NamespaceRef(_)
            | Expr::Shell(_)
            | Expr::ExecShell(_)
            | Expr::CommandSubstitution(_) => None,
        };
        child.or(Some(e))
    }
    fn stmts(ss: &[FuncStmt], off: usize) -> Option<&Expr> {
        ss.iter().find_map(|s| match s {
            FuncStmt::LocalVar(v) => search(&v.value, off),
            FuncStmt::TupleBinding { value, .. } => search(value, off),
            FuncStmt::Assignment { value, .. } | FuncStmt::FieldAssignment { value, .. } => {
                search(value, off)
            }
            FuncStmt::Expression(e, _) => search(e, off),
            FuncStmt::Break(_) | FuncStmt::Continue(_) => None,
            FuncStmt::Return(ReturnValue::Void, _) => None,
            FuncStmt::Return(ReturnValue::Expr(e), _) => search(e, off),
            FuncStmt::If(i) => search(&i.condition, off)
                .or_else(|| stmts(&i.then_stmts, off))
                .or_else(|| stmts(&i.else_stmts, off)),
            FuncStmt::For(statement) => {
                search(&statement.iterable, off).or_else(|| stmts(&statement.body, off))
            }
            FuncStmt::While(statement) => statement
                .condition
                .as_ref()
                .and_then(|condition| search(condition, off))
                .or_else(|| stmts(&statement.body, off)),
            FuncStmt::Try(statement) => {
                stmts(&statement.body, off).or_else(|| stmts(&statement.handler, off))
            }
        })
    }
    program.items.iter().find_map(|item| match item {
        TopLevelItem::Var(v) => v.value.as_ref().and_then(|e| search(e, offset)),
        TopLevelItem::Dynamic(v) => v.value.as_ref().and_then(|e| search(e, offset)),
        TopLevelItem::Struct(s) => s.items.iter().find_map(|i| match i {
            ObjectItem::Field(f) => match &f.value {
                Some(FieldValue::Expr(e)) => search(e, offset),
                _ => None,
            },
            ObjectItem::Spread(s) => search(&s.expr, offset),
        }),
        TopLevelItem::Function(f) => stmts(&f.body.stmts, offset),
        TopLevelItem::Impl(imp) => imp
            .methods
            .iter()
            .find_map(|method| stmts(&method.function.body.stmts, offset)),
        TopLevelItem::FunctionGroup(g) => g
            .functions
            .iter()
            .find_map(|f| stmts(&f.body.stmts, offset)),
        TopLevelItem::Statement(statement) => stmts(std::slice::from_ref(statement), offset),
        _ => None,
    })
}

/// Walk all function bodies in `program` and return `Some(has_else)` if any
/// `IfStmt` whose span contains `offset` is found.
pub fn find_if_at_offset(program: &Program, offset: usize) -> Option<bool> {
    for item in &program.items {
        match item {
            TopLevelItem::Function(fdecl) => {
                if let Some(has_else) = search_stmts_for_if(&fdecl.body.stmts, offset) {
                    return Some(has_else);
                }
            }
            TopLevelItem::Impl(imp) => {
                for method in &imp.methods {
                    if let Some(has_else) = search_stmts_for_if(&method.function.body.stmts, offset)
                    {
                        return Some(has_else);
                    }
                }
            }
            TopLevelItem::FunctionGroup(group) => {
                for function in &group.functions {
                    if let Some(has_else) = search_stmts_for_if(&function.body.stmts, offset) {
                        return Some(has_else);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn search_stmts_for_if(stmts: &[FuncStmt], offset: usize) -> Option<bool> {
    for stmt in stmts {
        if let FuncStmt::If(if_stmt) = stmt {
            if if_stmt.span.start <= offset && offset <= if_stmt.span.end {
                return Some(!if_stmt.else_stmts.is_empty());
            }
            if let Some(found) = search_stmts_for_if(&if_stmt.then_stmts, offset) {
                return Some(found);
            }
            if let Some(found) = search_stmts_for_if(&if_stmt.else_stmts, offset) {
                return Some(found);
            }
        }
    }
    None
}

/// Walk top-level var declarations and function bodies to find an `Index`
/// expression whose span contains `offset`. Returns the element type of the
/// indexed list when the source is a known global variable.
pub fn find_index_elem_type_at_offset(
    program: &Program,
    symbols: &SymbolTable,
    offset: usize,
) -> Option<SparType> {
    use spar::ast::Expr;

    fn expr_index_elem(expr: &Expr, symbols: &SymbolTable, offset: usize) -> Option<SparType> {
        match expr {
            Expr::Match { scrutinee, arms, .. } => expr_index_elem(scrutinee, symbols, offset)
                .or_else(|| arms.iter().find_map(|arm| expr_index_elem(&arm.body, symbols, offset))),
            Expr::Index {
                source,
                index,
                span,
            } => {
                if span.start <= offset && offset <= span.end {
                    // Resolve source to a List type
                    let elem_ty = match source.as_ref() {
                        Expr::NamespaceRef(nr) if nr.segments.len() == 1 => {
                            match symbols.globals.get(&nr.segments[0]) {
                                Some(spar::resolver::GlobalEntry::Var {
                                    ty: SparType::List(elem),
                                    ..
                                }) => Some(*elem.clone()),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if elem_ty.is_some() {
                        return elem_ty;
                    }
                }
                expr_index_elem(source, symbols, offset)
                    .or_else(|| expr_index_elem(index, symbols, offset))
            }
            Expr::BinaryOp(b) => expr_index_elem(&b.lhs, symbols, offset)
                .or_else(|| expr_index_elem(&b.rhs, symbols, offset)),
            Expr::Unary { operand, .. } => expr_index_elem(operand, symbols, offset),
            Expr::Await { value, .. } => expr_index_elem(value, symbols, offset),
            Expr::List(items, _) | Expr::Tuple(items, _) => items
                .iter()
                .find_map(|e| expr_index_elem(e, symbols, offset)),
            Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
                expr_index_elem(inner, symbols, offset)
            }
            Expr::FnCall(fc) => fc
                .args
                .iter()
                .find_map(|a| expr_index_elem(a, symbols, offset)),
            Expr::Call { args, .. } => args
                .iter()
                .find_map(|a| expr_index_elem(&a.value, symbols, offset)),
            Expr::Comprehension { source, body, .. } => expr_index_elem(source, symbols, offset)
                .or_else(|| expr_index_elem(body, symbols, offset)),
            Expr::String(s) => {
                use spar::ast::StringPart;
                s.parts.iter().find_map(|p| {
                    if let StringPart::Expr(e) = p {
                        expr_index_elem(e, symbols, offset)
                    } else {
                        None
                    }
                })
            }
            Expr::Object(items, _) => {
                use spar::ast::{FieldValue, ObjectItem};
                items.iter().find_map(|item| match item {
                    ObjectItem::Field(f) => match &f.value {
                        Some(FieldValue::Expr(e)) => expr_index_elem(e, symbols, offset),
                        _ => None,
                    },
                    ObjectItem::Spread(sp) => expr_index_elem(&sp.expr, symbols, offset),
                })
            }
            Expr::FieldAccess { base, .. } => expr_index_elem(base, symbols, offset),
            Expr::Closure { body, .. } => match body {
                spar::ast::ClosureBody::Expr(body) => expr_index_elem(body, symbols, offset),
                spar::ast::ClosureBody::Block(body) => {
                    stmts_index_elem(&body.stmts, symbols, offset)
                }
            },
            Expr::MethodCall { receiver, args, .. } => expr_index_elem(receiver, symbols, offset)
                .or_else(|| {
                    args.iter()
                        .find_map(|arg| expr_index_elem(arg, symbols, offset))
                }),
            Expr::StructuredPipe { input, stage, .. } => expr_index_elem(input, symbols, offset)
                .or_else(|| expr_index_elem(stage, symbols, offset)),
            Expr::Literal(_)
            | Expr::NamespaceRef(_)
            | Expr::Shell(_)
            | Expr::ExecShell(_)
            | Expr::CommandSubstitution(_) => None,
        }
    }

    fn stmts_index_elem(
        stmts: &[FuncStmt],
        symbols: &SymbolTable,
        offset: usize,
    ) -> Option<SparType> {
        use spar::ast::ReturnValue;
        for stmt in stmts {
            match stmt {
                FuncStmt::TupleBinding { value, .. } => {
                    if let Some(t) = expr_index_elem(value, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::LocalVar(lv) => {
                    if let Some(t) = expr_index_elem(&lv.value, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::Return(rv, _) => match rv {
                    ReturnValue::Void => {}
                    ReturnValue::Expr(e) => {
                        if let Some(t) = expr_index_elem(e, symbols, offset) {
                            return Some(t);
                        }
                    }
                },
                FuncStmt::If(if_stmt) => {
                    if let Some(t) = expr_index_elem(&if_stmt.condition, symbols, offset) {
                        return Some(t);
                    }
                    if let Some(t) = stmts_index_elem(&if_stmt.then_stmts, symbols, offset) {
                        return Some(t);
                    }
                    if let Some(t) = stmts_index_elem(&if_stmt.else_stmts, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::For(statement) => {
                    if let Some(t) = expr_index_elem(&statement.iterable, symbols, offset) {
                        return Some(t);
                    }
                    if let Some(t) = stmts_index_elem(&statement.body, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::While(statement) => {
                    if let Some(t) = statement
                        .condition
                        .as_ref()
                        .and_then(|condition| expr_index_elem(condition, symbols, offset))
                    {
                        return Some(t);
                    }
                    if let Some(t) = stmts_index_elem(&statement.body, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::Assignment { value, .. }
                | FuncStmt::FieldAssignment { value, .. }
                | FuncStmt::Expression(value, _) => {
                    if let Some(t) = expr_index_elem(value, symbols, offset) {
                        return Some(t);
                    }
                }
                FuncStmt::Break(_) | FuncStmt::Continue(_) => {}
                FuncStmt::Try(statement) => {
                    if let Some(t) = stmts_index_elem(&statement.body, symbols, offset) {
                        return Some(t);
                    }
                    if let Some(t) = stmts_index_elem(&statement.handler, symbols, offset) {
                        return Some(t);
                    }
                }
            }
        }
        None
    }

    for item in &program.items {
        match item {
            TopLevelItem::Var(vd) => {
                if let Some(v) = &vd.value {
                    if let Some(t) = expr_index_elem(v, symbols, offset) {
                        return Some(t);
                    }
                }
            }
            TopLevelItem::Function(fd) => {
                if let Some(t) = stmts_index_elem(&fd.body.stmts, symbols, offset) {
                    return Some(t);
                }
            }
            TopLevelItem::Impl(imp) => {
                for method in &imp.methods {
                    if let Some(t) = stmts_index_elem(&method.function.body.stmts, symbols, offset)
                    {
                        return Some(t);
                    }
                }
            }
            TopLevelItem::FunctionGroup(group) => {
                for function in &group.functions {
                    if let Some(t) = stmts_index_elem(&function.body.stmts, symbols, offset) {
                        return Some(t);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

// ── Hover formatters ──────────────────────────────────────────────────────────

fn format_hover_global(
    name: &str,
    entry: &GlobalEntry,
    constant: Option<&spar::ConfigValue>,
) -> String {
    let ty_str = match entry {
        GlobalEntry::Var { ty, exported, .. } => {
            let export_prefix = if *exported { "export " } else { "" };
            format!("{export_prefix}{}", format_spar_type(ty))
        }
        GlobalEntry::Dynamic { .. } => "dynamic".to_string(),
    };
    match constant {
        Some(value) => format!(
            "```spar\n(const) {}: {} = {}\n```",
            name,
            ty_str,
            const_display(value)
        ),
        None => format!("```spar\n(var) {}: {}\n```", name, ty_str),
    }
}

/// A folded constant as it would be written in source.
fn const_display(value: &spar::ConfigValue) -> String {
    match value {
        spar::ConfigValue::Int(v) => v.to_string(),
        spar::ConfigValue::Float(v) => format!("{v:?}"),
        spar::ConfigValue::Bool(v) => v.to_string(),
        spar::ConfigValue::Str(v) => format!("{v:?}"),
        _ => "…".to_string(),
    }
}

/// A declaration's own file, when known — hover on a symbol imported from
/// another file has no source text on hand to re-lex for `///` comments, so
/// callers pass `None` there rather than risk re-lexing the wrong file.
fn doc_suffix(source: Option<&str>, declaration_start: usize) -> String {
    source
        .and_then(|src| leading_documentation(src, declaration_start))
        .map(|doc| format!("\n\n{}", doc))
        .unwrap_or_default()
}

fn format_hover_struct(
    symbols: &SymbolTable,
    path: &[String],
    struct_entry: &StructEntry,
    source: Option<&str>,
) -> String {
    let struct_label = path.join(".");
    let field_list: String = struct_entry
        .fields
        .iter()
        .map(|(name, fentry)| {
            if fentry.ty == Some(SparType::InlineRecord) {
                format!(
                    "  {}: Record  // dynamic field of {}::{}",
                    name, struct_label, name
                )
            } else {
                let ty_str = fentry
                    .ty
                    .as_ref()
                    .map(format_spar_type)
                    .unwrap_or_else(|| resolve_field_type_display(symbols, path, name));
                format!("  {}: {}", name, ty_str)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "```spar\nstruct {} {{\n{}\n}}\n```{}",
        struct_label,
        field_list,
        doc_suffix(source, struct_entry.span.start)
    )
}

fn format_hover_function(name: &str, entry: &FunctionEntry, source: Option<&str>) -> String {
    let params_str = entry
        .params
        .iter()
        .map(|(pname, pty)| format!("{}: {}", pname, format_spar_type(pty)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "```spar\nfn {}({}) -> {}\n```{}",
        name,
        params_str,
        format_spar_type(&entry.ret),
        doc_suffix(source, entry.span.start)
    )
}

fn format_hover_type(name: &str, entry: &TypeEntry, source: &str) -> String {
    let field_list: String = entry
        .fields
        .iter()
        .map(|f| format!("  {}: {}", f.name, format_type_field_shape(&f.shape)))
        .collect::<Vec<_>>()
        .join("\n");
    let parameters = if entry.type_parameters.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            entry
                .type_parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "```spar\nstruct {name}{parameters} {{\n{field_list}\n}};\n```{}",
        doc_suffix(Some(source), entry.span.start)
    )
}

fn format_hover_enum(name: &str, entry: &EnumEntry, source: &str) -> String {
    format!(
        "```spar\nenum {name} {{ {} }}\n```{}",
        entry.variants.join(", "),
        doc_suffix(Some(source), entry.span.start)
    )
}

fn format_hover_enum_variant(enum_name: &str, variant: &str) -> String {
    format!("```spar\n{enum_name}::{variant}  // variant of enum {enum_name}\n```")
}

/// `type Name`/`enum Name`/`functionGroup Name` — bare declaration hover,
/// or a qualified `Name::member` reference (`EnumName::Variant`,
/// `GroupName::function`). Pulled out of the main `hover()` dispatch so it's
/// directly unit-testable without a `SparLanguageServer`/`Client` instance.
fn hover_type_enum_group(
    symbols: &SymbolTable,
    source: &str,
    pos: Position,
    word: &str,
) -> Option<String> {
    if let Some(entry) = symbols.types.get(word) {
        return Some(format_hover_type(word, entry, source));
    }
    if let Some(entry) = symbols.enums.get(word) {
        return Some(format_hover_enum(word, entry, source));
    }
    if let Some(entry) = symbols.function_groups.get(word) {
        return Some(format_hover_function_group(word, entry));
    }
    let prefix = path_prefix_before_word(source, pos)?;
    if prefix.len() != 1 {
        return None;
    }
    if let Some(entry) = symbols.enums.get(&prefix[0]) {
        if entry.variants.iter().any(|v| v == word) {
            return Some(format_hover_enum_variant(&prefix[0], word));
        }
    }
    if let Some(entry) = symbols.function_groups.get(&prefix[0]) {
        if let Some(member) = entry.functions.get(word) {
            return Some(format_hover_function(word, member, Some(source)));
        }
    }
    None
}

fn format_hover_function_group(name: &str, entry: &FunctionGroupEntry) -> String {
    let mut member_names: Vec<&String> = entry.functions.keys().collect();
    member_names.sort();
    let members: String = member_names
        .iter()
        .map(|member_name| {
            let f = &entry.functions[member_name.as_str()];
            let params = f
                .params
                .iter()
                .map(|(pname, pty)| format!("{}: {}", pname, format_spar_type(pty)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "  fn {member_name}({params}) -> {}",
                format_spar_type(&f.ret)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("```spar\nfunctionGroup {name} {{\n{members}\n}}\n```")
}

fn formatted_task_param(param: &spar::ast::TaskParam) -> String {
    let task = spar::ast::TaskDecl {
        name: "Hover".to_string(),
        name_span: param.span.clone(),
        params: vec![param.clone()],
        description: None,
        default: None,
        quiet: None,
        private: None,
        group: None,
        confirm: None,
        depends_on: Vec::new(),
        env: Vec::new(),
        cwd: None,
        run_blocks: Vec::new(),
        span: param.span.clone(),
        field_spans: Vec::new(),
        closing_span: param.span.clone(),
    };
    let program = Program {
        is_schema_file: false,
        load_env: None,
        no_env: false,
        shebang: None,
        items: vec![TopLevelItem::Task(Box::new(task.clone()))],
    };
    let formatted = format_program(&program, &FormatConfig::default());
    formatted
        .lines()
        .next()
        .and_then(|line| line.split_once('('))
        .and_then(|(_, rest)| rest.rsplit_once(')'))
        .map(|(param, _)| param.to_string())
        .unwrap_or_else(|| {
            let variadic = if param.variadic { "*" } else { "" };
            format!("{variadic}{}: {}", param.name, format_spar_type(&param.ty))
        })
}

fn format_hover_task(task: &spar::ast::TaskDecl) -> String {
    let params = task
        .params
        .iter()
        .map(formatted_task_param)
        .collect::<Vec<_>>()
        .join(", ");
    let mut value = format!("```spar\ntask {}({})\n```", task.name, params);
    if task.description.is_some() {
        let mut description_task = task.clone();
        description_task.params.clear();
        description_task.run_blocks.clear();
        let program = Program {
            is_schema_file: false,
            load_env: None,
            no_env: false,
            shebang: None,
            items: vec![TopLevelItem::Task(Box::new(description_task))],
        };
        let formatted = format_program(&program, &FormatConfig::default());
        if let Some(description) = formatted.lines().find_map(|line| {
            line.trim_start()
                .strip_prefix("description: ")
                .map(|text| text.trim_end_matches(';').trim_matches('"'))
                .filter(|text| !text.is_empty())
        }) {
            value.push_str("\n\n");
            value.push_str(description);
        }
    }
    if !task.depends_on.is_empty() {
        value.push_str("\n\nDepends on: `");
        value.push_str(
            &task
                .depends_on
                .iter()
                .map(|dependency| dependency.name.as_str())
                .collect::<Vec<_>>()
                .join("`, `"),
        );
        value.push('`');
    }
    value
}

fn format_hover_task_param(param: &spar::ast::TaskParam) -> String {
    format!(
        "```spar\n(task parameter) {}\n```",
        formatted_task_param(param)
    )
}

fn cursor_on_task_param_declaration(
    source: &str,
    param: &spar::ast::TaskParam,
    offset: usize,
) -> bool {
    find_ident_byte(source, param.span.start, &param.name)
        .is_some_and(|start| start <= offset && offset <= start + param.name.len())
}

fn task_hover_at_offset(
    program: &Program,
    source: &str,
    offset: usize,
    word: &str,
) -> Option<String> {
    for item in &program.items {
        let TopLevelItem::Task(task) = item else {
            continue;
        };
        if task.name == word && task.name_span.start <= offset && offset <= task.name_span.end {
            return Some(format_hover_task(task));
        }
        if let Some(param) = task.params.iter().find(|param| {
            param.name == word && cursor_on_task_param_declaration(source, param, offset)
        }) {
            return Some(format_hover_task_param(param));
        }
        for block in &task.run_blocks {
            let header_word = [&block.shell_span, &block.os_span]
                .into_iter()
                .flatten()
                .find(|span| span.start <= offset && offset <= span.end);
            if header_word.is_some() {
                if let Some(text) = run_header_hover(word) {
                    return Some(text);
                }
            }
        }
        // Hovering a `dependsOn: [Build]` entry shows the referenced task's
        // own signature, same as hovering its declaration would.
        if let Some(dep) = task
            .depends_on
            .iter()
            .find(|dep| dep.name == word && dep.span.start <= offset && offset <= dep.span.end)
        {
            if let Some(referenced) = program.items.iter().find_map(|it| match it {
                TopLevelItem::Task(t) if t.name == dep.name => Some(t.as_ref()),
                _ => None,
            }) {
                return Some(format_hover_task(referenced));
            }
        }
    }

    let (task, _, _) = task_at_offset(program, source, offset)?;
    let spar::ast::Expr::NamespaceRef(reference) = task_interpolation_at_offset(task, offset)?
    else {
        return None;
    };
    if reference.segments.len() != 1 || reference.segments[0] != word {
        return None;
    }
    task.params
        .iter()
        .find(|param| param.name == word)
        .map(format_hover_task_param)
}

fn format_hover_indexed_method(symbol: &IndexedSymbol) -> Option<String> {
    let signature = symbol.signature.as_ref()?;
    let receiver = match symbol.method_receiver {
        Some(IndexedMethodReceiver::Shared) => "self",
        Some(IndexedMethodReceiver::Mutable) => "mut self",
        Some(IndexedMethodReceiver::Static) => "static",
        None => "method",
    };
    let visibility = if symbol.private { "private " } else { "" };
    let mut value = format!(
        "```spar\n{visibility}method {}::{} [{}]\n{}\n```",
        symbol.container_name.as_deref().unwrap_or("?"),
        symbol.name,
        receiver,
        signature.label()
    );
    if let Some(documentation) = &symbol.documentation {
        value.push_str("\n\n");
        value.push_str(documentation);
    }
    Some(value)
}

fn indexed_method_hover_at(
    uri: &Url,
    state: &DocumentState,
    pos: Position,
    index: &WorkspaceIndex,
) -> Option<String> {
    let symbol = method_symbol_at_position(uri, state, pos, index)?;
    format_hover_indexed_method(symbol)
}

fn local_binding_hover_at(state: &DocumentState, pos: Position) -> Option<String> {
    let name = word_at_position(&state.source, pos);
    if name.is_empty() {
        return None;
    }
    let offset = lsp_pos_to_byte_offset(&state.source, pos);
    let binding = local_binding_at_offset(state, &name, offset)?;
    let mut ty = None;
    let suffix = state.source.get(binding.decl_end..)?;
    let trimmed = suffix.trim_start();
    if let Some(after_colon) = trimmed.strip_prefix(':') {
        let value = after_colon
            .split([',', ')', '=', '{', ';'])
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        ty = value.map(ToString::to_string);
    }
    Some(match ty {
        Some(ty) => format!("```spar\n(local binding) {name}: {ty}\n```"),
        None => format!("```spar\n(local binding) {name}\n```"),
    })
}

/// Hover text for the optional shell / OS words in `run [shell] [os] { }`.
fn run_header_hover(word: &str) -> Option<String> {
    let text = match word {
        "spar" => "**spar** \u{2014} run this block with the native Spar shell language (the default). `${expr}`, `$HOME` and `$(cmd)` work as in a task body; runs in-process on every OS.",
        "bash" => "**bash** \u{2014} run this block with `bash -c`. The body is raw bash; `${expr}` still interpolates Spar values.",
        "linux" | "macos" | "windows" => {
            return Some(format!(
                "**{word}** \u{2014} this block only runs on {word}. A `run` block with no OS is the fallback when no OS-specific block matches. A task has at most one `run` block per OS."
            ));
        }
        _ => return None,
    };
    Some(text.to_string())
}
