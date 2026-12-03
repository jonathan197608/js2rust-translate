use oxc::allocator::Allocator;
use oxc::ast::ast::*;
use oxc::ast_visit::Visit;
use oxc::parser::Parser;
use oxc::span::{GetSpan, SourceType};

// ============================================================================
// LineIndex — byte offset to 1-based line number mapping
// ============================================================================

struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { line_starts }
    }

    /// Returns 1-based line number for the given byte offset.
    fn line_of(&self, offset: u32) -> usize {
        self.line_starts.partition_point(|&s| s <= offset as usize)
    }
}

// ============================================================================
// AstVisitor — walks the full AST tree to collect gate-relevant info
// ============================================================================

struct AstVisitor<'a> {
    source: &'a str,
    line_index: LineIndex,
    lines: Vec<String>,

    // G1
    fields_declarations: Vec<(usize, String)>,
    load_calls: Vec<(usize, String)>,

    // G2
    graphql_calls: Vec<(usize, String, String)>,

    // G3
    optional_chaining_count: usize,
    property_accesses: Vec<(usize, String, String)>,

    // G4
    typeof_usages: Vec<(usize, String)>,

    // G5
    dynamic_property_accesses: Vec<(usize, String)>,

    // G6
    function_declarations: Vec<(usize, String, bool)>,
}

impl<'a> AstVisitor<'a> {
    fn extract_literal_content(text: &str) -> String {
        if text.len() >= 2 {
            let bytes = text.as_bytes();
            if bytes[0] == b'`' && bytes[text.len() - 1] == b'`' {
                return text[1..text.len() - 1].to_string();
            }
            if (bytes[0] == b'"' && bytes[text.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[text.len() - 1] == b'\'')
            {
                return text[1..text.len() - 1].to_string();
            }
        }
        text.to_string()
    }
}

impl<'a> Visit<'a> for AstVisitor<'a> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let line = self.line_index.line_of(it.span.start);

        if it.optional {
            self.optional_chaining_count += 1;
        }

        if let Expression::Identifier(ident) = &it.callee {
            let name_str = ident.name.to_string();
            match &*name_str {
                "graphql" | "graphqlThrow" | "gql" | "gql_complete" => {
                    if let Some(arg) = it.arguments.first() {
                        let arg_text = if let Some(expr) = arg.as_expression() {
                            expr.span().source_text(self.source).to_string()
                        } else {
                            String::new()
                        };
                        self.graphql_calls.push((line, name_str.clone(), arg_text));
                    }
                }
                "load" => {
                    if let Some(arg) = it.arguments.get(1) {
                        let arg_text = if let Some(expr) = arg.as_expression() {
                            expr.span().source_text(self.source).to_string()
                        } else {
                            String::new()
                        };
                        self.load_calls.push((line, arg_text));
                    }
                }
                _ => {}
            }
        }

        oxc::ast_visit::walk::walk_call_expression(self, it);
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        for declarator in &it.declarations {
            if let Some(name) = declarator.id.get_identifier_name() {
                let name_str = name.to_string();
                if name_str == "fields" {
                    if let Some(init) = &declarator.init {
                        let text = init.span().source_text(self.source);
                        let content = Self::extract_literal_content(text);
                        let line = self.line_index.line_of(declarator.span.start);
                        self.fields_declarations.push((line, content));
                    }
                }
            }
        }
        oxc::ast_visit::walk::walk_variable_declaration(self, it);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        if it.optional {
            self.optional_chaining_count += 1;
        }

        // G5: dynamic = not a numeric literal, not a static string literal
        let is_dynamic = match &it.expression {
            Expression::NumericLiteral(_) => false,
            Expression::StringLiteral(_) => false,
            Expression::TemplateLiteral(tl) => !tl.expressions.is_empty(),
            _ => true,
        };

        if is_dynamic {
            let line = self.line_index.line_of(it.span.start);
            let text = it.span.source_text(self.source);
            self.dynamic_property_accesses
                .push((line, text.to_string()));
        }

        oxc::ast_visit::walk::walk_computed_member_expression(self, it);
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if it.optional {
            self.optional_chaining_count += 1;
        }

        let prop_name = it.property.name.to_string();
        if prop_name != "length" && prop_name != "prototype" && prop_name != "constructor" {
            let line = self.line_index.line_of(it.span.start);
            let obj_text = it.object.span().source_text(self.source);
            self.property_accesses
                .push((line, obj_text.to_string(), prop_name));
        }

        oxc::ast_visit::walk::walk_static_member_expression(self, it);
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        if matches!(it.operator, UnaryOperator::Typeof) {
            let line = self.line_index.line_of(it.span.start);
            let text = it.span.source_text(self.source);
            self.typeof_usages.push((line, text.to_string()));
        }
        oxc::ast_visit::walk::walk_unary_expression(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: oxc::semantic::ScopeFlags) {
        if it.r#type == FunctionType::FunctionDeclaration {
            if let Some(id) = &it.id {
                let line = self.line_index.line_of(it.span.start);
                let fn_name = id.name.to_string();
                let has_jsdoc = JsFileInfo::has_jsdoc_above(&self.lines, line);
                self.function_declarations.push((line, fn_name, has_jsdoc));
            }
        }
        oxc::ast_visit::walk::walk_function(self, it, flags);
    }
}

// ============================================================================
// JsFileInfo — extracted info for gate checking
// ============================================================================

#[derive(Debug, Clone)]
pub struct JsFileInfo {
    pub file_path: String,
    pub content: String,
    pub lines: Vec<String>,

    // G0
    pub parse_error: Option<String>,

    // G1
    pub fields_declarations: Vec<(usize, String)>,
    pub load_calls: Vec<(usize, String)>,

    // G2
    pub graphql_calls: Vec<(usize, String, String)>,

    // G3
    pub optional_chaining_count: usize,
    pub property_accesses: Vec<(usize, String, String)>,

    // G4
    pub typeof_usages: Vec<(usize, String)>,

    // G5
    pub dynamic_property_accesses: Vec<(usize, String)>,

    // G6
    pub function_declarations: Vec<(usize, String, bool)>,

    // G7
    pub top_level_mutable_vars: Vec<(usize, String, String)>,
    pub top_level_consts: Vec<(usize, String)>,

    pub line_count: usize,
    pub has_imports: bool,
    pub has_export: bool,
}

impl JsFileInfo {
    pub fn parse(file_path: &str, content: &str) -> JsFileInfo {
        let allocator = Allocator::default();
        let source_type = SourceType::from_path(file_path).unwrap_or_default();
        let ret = Parser::new(&allocator, content, source_type).parse();

        let lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
        let line_count = lines.len();

        // G0: oxc parse failed?
        // A file with only comments (e.g. JSDoc typedef declarations) will have
        // an empty program.body but is NOT a parse failure. Only fail on fatal
        // errors or actual diagnostics.
        let has_diagnostics = !ret.diagnostics.is_empty();
        if ret.fatal_error || has_diagnostics {
            let errors: Vec<String> = ret
                .diagnostics
                .iter()
                .map(|d| {
                    let msg = d.message.to_string();
                    let label = d.labels.first().and_then(|l| l.label()).unwrap_or_default();
                    if label.is_empty() {
                        msg
                    } else {
                        format!("{msg}: {label}")
                    }
                })
                .take(5)
                .collect();
            let error_summary = if errors.is_empty() {
                "Fatal parse error (no diagnostics available)".to_string()
            } else {
                errors.join("; ")
            };
            return JsFileInfo {
                file_path: file_path.to_string(),
                content: content.to_string(),
                lines,
                parse_error: Some(error_summary),
                fields_declarations: Vec::new(),
                load_calls: Vec::new(),
                graphql_calls: Vec::new(),
                optional_chaining_count: 0,
                property_accesses: Vec::new(),
                typeof_usages: Vec::new(),
                dynamic_property_accesses: Vec::new(),
                function_declarations: Vec::new(),
                top_level_mutable_vars: Vec::new(),
                top_level_consts: Vec::new(),
                line_count,
                has_imports: false,
                has_export: false,
            };
        }

        let program = &ret.program;
        let line_index = LineIndex::new(content);

        let mut visitor = AstVisitor {
            source: content,
            line_index: LineIndex::new(content),
            lines: lines.clone(),
            fields_declarations: Vec::new(),
            load_calls: Vec::new(),
            graphql_calls: Vec::new(),
            optional_chaining_count: 0,
            property_accesses: Vec::new(),
            typeof_usages: Vec::new(),
            dynamic_property_accesses: Vec::new(),
            function_declarations: Vec::new(),
        };

        visitor.visit_program(program);

        // G7: only direct children of program.body are module-scope
        let mut top_level_mutable_vars = Vec::new();
        let mut top_level_consts = Vec::new();
        for stmt in &program.body {
            Self::collect_top_level_var(
                stmt,
                &line_index,
                &mut top_level_mutable_vars,
                &mut top_level_consts,
            );
        }

        let has_imports = program
            .body
            .iter()
            .any(|stmt| matches!(stmt, Statement::ImportDeclaration(_)));
        let has_export = program.body.iter().any(|stmt| {
            matches!(
                stmt,
                Statement::ExportNamedDeclaration(_)
                    | Statement::ExportDefaultDeclaration(_)
                    | Statement::ExportAllDeclaration(_)
                    | Statement::ExportDeclaration(_)
            )
        });

        JsFileInfo {
            file_path: file_path.to_string(),
            content: content.to_string(),
            lines,
            parse_error: None,
            fields_declarations: visitor.fields_declarations,
            load_calls: visitor.load_calls,
            graphql_calls: visitor.graphql_calls,
            optional_chaining_count: visitor.optional_chaining_count,
            property_accesses: visitor.property_accesses,
            typeof_usages: visitor.typeof_usages,
            dynamic_property_accesses: visitor.dynamic_property_accesses,
            function_declarations: visitor.function_declarations,
            top_level_mutable_vars,
            top_level_consts,
            line_count,
            has_imports,
            has_export,
        }
    }

    fn collect_top_level_var(
        stmt: &Statement,
        line_index: &LineIndex,
        mutable_vars: &mut Vec<(usize, String, String)>,
        consts: &mut Vec<(usize, String)>,
    ) {
        match stmt {
            Statement::VariableDeclaration(decl) => {
                Self::process_var_decl(decl, line_index, mutable_vars, consts);
            }
            Statement::ExportDeclaration(export_decl) => {
                if let Declaration::VariableDeclaration(var_decl) = &export_decl.declaration {
                    Self::process_var_decl(var_decl, line_index, mutable_vars, consts);
                }
            }
            _ => {}
        }
    }

    fn process_var_decl(
        decl: &VariableDeclaration,
        line_index: &LineIndex,
        mutable_vars: &mut Vec<(usize, String, String)>,
        consts: &mut Vec<(usize, String)>,
    ) {
        let line = line_index.line_of(decl.span.start);
        for declarator in &decl.declarations {
            if let Some(name) = declarator.id.get_identifier_name() {
                let name_str = name.to_string();
                match decl.kind {
                    VariableDeclarationKind::Let => {
                        mutable_vars.push((line, "let".to_string(), name_str));
                    }
                    VariableDeclarationKind::Var => {
                        mutable_vars.push((line, "var".to_string(), name_str));
                    }
                    VariableDeclarationKind::Const => {
                        consts.push((line, name_str));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Check if there's a JSDoc comment block ending just before the given
    /// 1-based line number.
    fn has_jsdoc_above(lines: &[String], fn_line: usize) -> bool {
        if fn_line <= 1 {
            return false;
        }
        let mut i = fn_line - 2;
        loop {
            let line = match lines.get(i) {
                Some(l) => l,
                None => return false,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                if i == 0 {
                    return false;
                }
                i -= 1;
                continue;
            }
            if trimmed.contains("*/") {
                let mut j = i;
                loop {
                    if lines.get(j).is_some_and(|l| l.contains("/**")) {
                        return true;
                    }
                    if j == 0 {
                        return false;
                    }
                    j -= 1;
                }
            }
            if !trimmed.starts_with('*') && !trimmed.starts_with("//") {
                return false;
            }
            if i == 0 {
                return false;
            }
            i -= 1;
        }
    }
}
