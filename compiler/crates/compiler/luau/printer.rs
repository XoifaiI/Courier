//! Prints the AST as Luau.

use std::fmt::Write as _;

use super::ast::{
    Arena, BinOp, Branch, Call, CallStyle, Compile, Declaration, Entry, Expr, ExprId, Function, Name, Stmt, TableStyle,
    TypeBody, TypeField,
};
use super::own_names::OwnNames;

/// What is wrapped in parentheses wherever it is an operand: an if-expression, a function and a
/// cast. A cast is wrapped because what follows its type could read as more of the type
/// (`X :: T < 3` as a generic).
const LOOSEST: u8 = 0;

/// A unary operator: `not`, `#` or a negative number. It binds tighter than any binary
/// operator.
const UNARY: u8 = 7;

/// A literal, table or `...`. It needs no parentheses as an operand, but needs them where it is
/// called or indexed (`("x"):len()`). A cast prints its operand at least this tight.
const SIMPLE: u8 = 9;

/// A name, field, index or call. It needs parentheses nowhere.
const PREFIX: u8 = 10;

/// How tightly a binary operator binds, in Luau's order. 4 is Luau's `..`, which generated code
/// does not use.
fn binary_precedence(op: BinOp) -> u8 {
    match op {
        BinOp::Or => 1,
        BinOp::And => 2,
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Eq | BinOp::Ne => 3,
        BinOp::Add | BinOp::Sub => 5,
        BinOp::Mul | BinOp::FloorDiv => 6,
    }
}

/// Whether `a op (b op c)` is taken to equal `(a op b) op c`, so the right side needs no
/// parentheses at the same precedence. For `+` and `*` on numbers that holds exactly only while
/// every value is a whole number below 2^53.
fn is_associative(op: BinOp) -> bool {
    matches!(op, BinOp::Add | BinOp::Mul | BinOp::Or | BinOp::And)
}

/// A number as Luau source: a whole number without a fraction. A value that is not finite
/// prints as `inf` or `NaN`, which Luau does not read as a number.
pub fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 { format!("{}", value as i64) } else { format!("{value:?}") }
}

/// `text` as a Luau string literal on one line: quotes, backslashes and control characters
/// are escaped. Other characters, UTF-8 included, are written as they are.
fn quote(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            control if control.is_ascii_control() => {
                let _ = write!(out, r"\x{:02X}", u32::from(control));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

struct Printer<'p, 'a> {
    arena: &'p Arena<'a>,
    names: OwnNames<'a>,
    out: String,
}

impl Printer<'_, '_> {
    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.out.push('\t');
        }
    }

    fn name(&mut self, name: Name) {
        match name {
            Name::Fixed(text) => self.out.push_str(text),
            Name::Field(field) => self.out.push_str(self.names.field(field)),
            Name::Symbol(id) => self.out.push_str(self.names.symbol(id, &self.arena.symbols[id as usize])),
            Name::Temp(letter, number) => {
                let _ = write!(self.out, "{letter}{number}");
            }
        }
    }

    /// Prints each item with `each`, with commas between.
    fn separated<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        for (position, item) in items.iter().enumerate() {
            if position > 0 {
                self.out.push_str(", ");
            }
            each(self, item);
        }
    }

    /// `name: type`.
    fn typed(&mut self, name: Name, ty: &str) {
        self.name(name);
        let _ = write!(self.out, ": {ty}");
    }

    fn names(&mut self, names: &[Name]) {
        self.separated(names, |printer, name| printer.name(*name));
    }

    /// A function's parameters and return type: `(A: T, ...: any): R`.
    fn signature(&mut self, function: &Function) {
        self.out.push('(');
        self.separated(&function.parameters, |printer, parameter| printer.typed(parameter.name, &parameter.ty));
        if function.vararg {
            self.out.push_str(if function.parameters.is_empty() { "...: any" } else { ", ...: any" });
        }
        self.out.push(')');
        if let Some(returns) = &function.returns {
            let _ = write!(self.out, ": {returns}");
        }
    }

    fn list(&mut self, items: &[ExprId], depth: usize) {
        self.separated(items, |printer, item| printer.expr(*item, depth));
    }

    fn block(&mut self, block: &[Stmt], depth: usize) {
        for statement in block {
            self.statement(statement, depth);
        }
    }

    /// A loop's or function's block, a tab deeper, then its `end`.
    fn body(&mut self, block: &[Stmt], depth: usize) {
        self.block(block, depth + 1);
        self.indent(depth);
        self.out.push_str("end\n");
    }

    fn statement(&mut self, statement: &Stmt, depth: usize) {
        if !matches!(statement, Stmt::Verbatim(_) | Stmt::Blank | Stmt::Slot(_)) {
            self.indent(depth);
        }
        match statement {
            Stmt::Local { name, ty, value } => {
                self.out.push_str("local ");
                self.name(*name);
                if let Some(ty) = ty {
                    let _ = write!(self.out, ": {ty}");
                }
                self.out.push_str(" = ");
                self.expr(*value, depth);
                self.out.push('\n');
            }
            Stmt::Locals { names, ty, value } => {
                self.out.push_str("local ");
                match ty {
                    Some(ty) => self.separated(names, |printer, name| printer.typed(*name, ty)),
                    None => self.names(names),
                }
                self.out.push_str(" = ");
                self.expr(*value, depth);
                self.out.push('\n');
            }
            Stmt::Declare(declared) => {
                self.out.push_str("local ");
                self.separated(declared, |printer, Declaration { name, ty }| match ty {
                    Some(ty) => printer.typed(*name, ty),
                    None => printer.name(*name),
                });
                self.out.push('\n');
            }
            Stmt::Assign(targets, values) => {
                self.list(targets, depth);
                self.out.push_str(" = ");
                self.list(values, depth);
                self.out.push('\n');
            }
            Stmt::Compound(target, op, value) => {
                self.expr(*target, depth);
                let _ = write!(self.out, " {} ", op.symbol());
                self.expr(*value, depth);
                self.out.push('\n');
            }
            Stmt::Call { call, style: CallStyle::OneLine } => {
                self.call(call, depth);
                self.out.push('\n');
            }
            Stmt::Call { call, style: CallStyle::ArgumentPerLine } => self.call_per_line(call, depth),
            Stmt::If { branches, otherwise } => {
                for (position, Branch { condition, body }) in branches.iter().enumerate() {
                    if position > 0 {
                        self.indent(depth);
                    }
                    self.out.push_str(if position == 0 { "if " } else { "elseif " });
                    self.expr(*condition, depth);
                    self.out.push_str(" then\n");
                    self.block(body, depth + 1);
                }
                if let Some(body) = otherwise {
                    self.indent(depth);
                    self.out.push_str("else\n");
                    self.block(body, depth + 1);
                }
                self.indent(depth);
                self.out.push_str("end\n");
            }
            Stmt::While { condition, body } => {
                self.out.push_str("while ");
                self.expr(*condition, depth);
                self.out.push_str(" do\n");
                self.body(body, depth);
            }
            Stmt::For { variable, from, to, body } => {
                self.out.push_str("for ");
                self.name(*variable);
                self.out.push_str(" = ");
                self.expr(*from, depth);
                self.out.push_str(", ");
                self.expr(*to, depth);
                self.out.push_str(" do\n");
                self.body(body, depth);
            }
            Stmt::ForIn { names, values, body } => {
                self.out.push_str("for ");
                self.names(names);
                self.out.push_str(" in ");
                self.list(values, depth);
                self.out.push_str(" do\n");
                self.body(body, depth);
            }
            Stmt::Do(body) => {
                self.out.push_str("do\n");
                self.body(body, depth);
            }
            Stmt::Return(values) => {
                self.out.push_str("return");
                if !values.is_empty() {
                    self.out.push(' ');
                    self.list(values, depth);
                }
                self.out.push('\n');
            }
            Stmt::Break => self.out.push_str("break\n"),
            Stmt::Function { name, function } => {
                if function.compile == Compile::Native {
                    self.out.push_str("@native\n");
                    self.indent(depth);
                }
                self.out.push_str("local function ");
                self.name(*name);
                self.signature(function);
                self.out.push('\n');
                self.body(&function.body, depth);
            }
            Stmt::TypeAlias { name, generics, body } => match body {
                TypeBody::Inline(ty) => {
                    let _ = writeln!(self.out, "export type {name}{generics} = {ty}");
                }
                TypeBody::Fields(fields) => {
                    let _ = writeln!(self.out, "export type {name}{generics} = {{");
                    for TypeField { name: field, ty } in fields {
                        self.indent(depth + 1);
                        let _ = writeln!(self.out, "{field}: {ty},");
                    }
                    self.indent(depth);
                    self.out.push_str("}\n");
                }
            },
            Stmt::Verbatim(text) => self.out.push_str(text),
            Stmt::Blank => self.out.push('\n'),
            Stmt::Slot(_) => {}
        }
    }

    /// What a call is made on: `callee` or `object:method`.
    fn call_target(&mut self, call: &Call, depth: usize) {
        match call {
            Call::Function { callee, .. } => self.operand(*callee, PREFIX, depth),
            Call::Method { object, method, .. } => {
                self.operand(*object, PREFIX, depth);
                let _ = write!(self.out, ":{method}");
            }
        }
    }

    fn call(&mut self, call: &Call, depth: usize) {
        self.call_target(call, depth);
        self.out.push('(');
        self.list(self.arena.list(call.arguments()), depth);
        self.out.push(')');
    }

    /// A call with each argument on its own line.
    fn call_per_line(&mut self, call: &Call, depth: usize) {
        self.call_target(call, depth);
        let arguments = self.arena.list(call.arguments());
        if arguments.is_empty() {
            self.out.push_str("()\n");
            return;
        }
        self.out.push_str("(\n");
        for (position, argument) in arguments.iter().enumerate() {
            self.indent(depth + 1);
            self.expr(*argument, depth + 1);
            self.out.push_str(if position + 1 < arguments.len() { ",\n" } else { "\n" });
        }
        self.indent(depth);
        self.out.push_str(")\n");
    }

    /// How tightly `id` binds as an operand.
    fn precedence(&self, id: ExprId) -> u8 {
        match self.arena.expr(id) {
            Expr::Binary(op, ..) => binary_precedence(*op),
            Expr::Not(_) | Expr::Length(_) => UNARY,
            Expr::If { .. } | Expr::Cast(..) | Expr::Function(_) => LOOSEST,
            Expr::Number(value) if *value < 0.0 => UNARY,
            Expr::Number(_)
            | Expr::Hex(_)
            | Expr::Str(_)
            | Expr::Nil
            | Expr::Bool(_)
            | Expr::Vararg
            | Expr::Table(..) => SIMPLE,
            Expr::Name(_) | Expr::Field(..) | Expr::Index(..) | Expr::Call(_) => PREFIX,
        }
    }

    /// Prints `id`, in parentheses if it binds looser than `needed`.
    fn operand(&mut self, id: ExprId, needed: u8, depth: usize) {
        if self.precedence(id) < needed {
            self.out.push('(');
            self.expr(id, depth);
            self.out.push(')');
        } else {
            self.expr(id, depth);
        }
    }

    fn expr(&mut self, id: ExprId, depth: usize) {
        let arena = self.arena;
        match arena.expr(id) {
            Expr::Name(name) => self.name(*name),
            Expr::Field(object, field) => {
                self.operand(*object, PREFIX, depth);
                self.out.push('.');
                self.out.push_str(field);
            }
            Expr::Index(object, key) => {
                self.operand(*object, PREFIX, depth);
                self.out.push('[');
                self.expr(*key, depth);
                self.out.push(']');
            }
            Expr::Call(call) => self.call(call, depth),
            Expr::Number(value) => self.out.push_str(&number(*value)),
            Expr::Hex(value) => {
                let _ = write!(self.out, "0x{value:X}");
            }
            Expr::Str(text) => quote(&mut self.out, text),
            Expr::Nil => self.out.push_str("nil"),
            Expr::Bool(value) => self.out.push_str(if *value { "true" } else { "false" }),
            Expr::Vararg => self.out.push_str("..."),
            Expr::Binary(op, left, right) => {
                let own = binary_precedence(*op);
                let right_needed = if is_associative(*op) { own } else { own + 1 };
                self.operand(*left, own, depth);
                let _ = write!(self.out, " {} ", op.symbol());
                self.operand(*right, right_needed, depth);
            }
            Expr::Not(inner) => {
                self.out.push_str("not ");
                self.operand(*inner, UNARY, depth);
            }
            Expr::Length(inner) => {
                self.out.push('#');
                self.operand(*inner, UNARY, depth);
            }
            Expr::If { condition, then, otherwise } => {
                self.out.push_str("if ");
                self.expr(*condition, depth);
                self.out.push_str(" then ");
                self.expr(*then, depth);
                let mut rest = *otherwise;
                while let Expr::If { condition, then, otherwise } = arena.expr(rest) {
                    self.out.push_str(" elseif ");
                    self.expr(*condition, depth);
                    self.out.push_str(" then ");
                    self.expr(*then, depth);
                    rest = *otherwise;
                }
                self.out.push_str(" else ");
                self.expr(rest, depth);
            }
            Expr::Table(entries, style) => self.table(arena.entries(entries), *style, depth),
            Expr::Cast(inner, ty) => {
                self.operand(*inner, SIMPLE, depth);
                let _ = write!(self.out, " :: {ty}");
            }
            Expr::Function(id) => {
                let function = arena.function_at(*id);
                if function.compile == Compile::Native {
                    self.out.push_str("@native ");
                }
                self.out.push_str("function");
                self.signature(function);
                self.out.push('\n');
                self.block(&function.body, depth + 1);
                self.indent(depth);
                self.out.push_str("end");
            }
        }
    }

    fn table(&mut self, entries: &[Entry], style: TableStyle, depth: usize) {
        if entries.is_empty() {
            self.out.push_str("{}");
            return;
        }
        match style {
            TableStyle::OneLine => self.table_on_one_line(entries, depth),
            TableStyle::EntryPerLine => self.table_entry_per_line(entries, depth),
        }
    }

    fn table_on_one_line(&mut self, entries: &[Entry], depth: usize) {
        self.out.push_str("{ ");
        self.separated(entries, |printer, entry| printer.entry(entry, depth));
        self.out.push_str(" }");
    }

    fn table_entry_per_line(&mut self, entries: &[Entry], depth: usize) {
        self.out.push_str("{\n");
        for entry in entries {
            self.indent(depth + 1);
            self.entry(entry, depth);
            self.out.push_str(",\n");
        }
        self.indent(depth);
        self.out.push('}');
    }

    fn entry(&mut self, entry: &Entry, depth: usize) {
        if let Some(key) = &entry.key {
            let _ = write!(self.out, "{key} = ");
        }
        self.expr(entry.value, depth + 1);
    }
}

/// Prints a block of statements as Luau source.
pub fn print(arena: &Arena, block: &[Stmt]) -> String {
    let names = OwnNames::of(arena, block);
    let mut printer = Printer { arena, names, out: String::with_capacity(block.len() * 48) };
    printer.block(block, 0);
    printer.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::luau::ast::{Ast, Entry, TypedName, decrease, increase, local, scale};

    fn printed(build: impl FnOnce(&Ast<'static>) -> Vec<Stmt<'static>>) -> String {
        let ast = Ast::default();
        let block = build(&ast);
        print(&ast.finish(), &block)
    }

    #[test]
    fn parentheses_follow_precedence() {
        let text = printed(|ast| {
            let scaled = ast.mul(ast.add(ast.fixed("A"), ast.number(1)), ast.number(8));
            let chain = ast.sum([ast.fixed("A"), ast.mul(ast.fixed("B"), ast.number(4)), ast.fixed("C")]);
            let nested = ast.sub(ast.fixed("A"), ast.sub(ast.fixed("B"), ast.fixed("C")));
            vec![local(Name::Fixed("X"), scaled), local(Name::Fixed("Y"), chain), local(Name::Fixed("Z"), nested)]
        });
        assert_eq!(text, "local X = (A + 1) * 8\nlocal Y = A + B * 4 + C\nlocal Z = A - (B - C)\n");
    }

    #[test]
    fn literals_are_wrapped_where_they_are_called_or_indexed() {
        let text = printed(|ast| {
            let length = ast.method(ast.string("x"), "len", []);
            let empty = ast.field(ast.table([], TableStyle::OneLine), "X");
            let first = ast.index(ast.vararg(), ast.number(1));
            let named = ast.method(ast.field(ast.fixed("A"), "B"), "C", []);
            let cast = ast.cast(ast.number(5), "number");
            vec![
                local(Name::Fixed("L"), length),
                local(Name::Fixed("E"), empty),
                local(Name::Fixed("F"), first),
                local(Name::Fixed("N"), named),
                local(Name::Fixed("C"), cast),
            ]
        });
        assert_eq!(
            text,
            "local L = (\"x\"):len()\nlocal E = ({}).X\nlocal F = (...)[1]\nlocal N = A.B:C()\nlocal C = 5 :: number\n"
        );
    }

    #[test]
    fn negative_offsets_read_as_additions() {
        let text = printed(|ast| {
            vec![
                local(Name::Temp('V', 1), ast.minus(ast.fixed("A"), -100.0)),
                local(Name::Temp('V', 2), ast.minus(ast.fixed("A"), 2.5)),
            ]
        });
        assert_eq!(text, "local V1 = A + 100\nlocal V2 = A - 2.5\n");
    }

    #[test]
    fn closures_indent_their_bodies() {
        let text = printed(|ast| {
            let closure = |ast: &Ast<'static>| {
                let parameters = vec![TypedName::new(Name::Fixed("A"), "number")];
                ast.function(Compile::Interpreted, parameters, None, vec![Stmt::Return(vec![ast.fixed("A")])])
            };
            let table = ast.table([Entry { key: Some("F".into()), value: closure(ast) }], TableStyle::EntryPerLine);
            let called = ast.call(closure(ast), []);
            vec![local(Name::Fixed("T"), table), local(Name::Fixed("X"), called)]
        });
        assert_eq!(
            text,
            "local T = {\n\tF = function(A: number)\n\t\treturn A\n\tend,\n}\nlocal X = (function(A: number)\n\treturn A\nend)()\n"
        );
    }

    #[test]
    fn native_functions_carry_the_attribute_where_luau_reads_it() {
        let text = printed(|ast| {
            let body = || vec![Stmt::Return(vec![ast.fixed("A")])];
            let parameters = || vec![TypedName::new(Name::Fixed("A"), "number")];
            let closure = ast.function(Compile::Native, parameters(), Some("number".into()), body());
            let function = Function::new(Compile::Native, parameters(), Some("number".into()), body());
            let local_function = Stmt::Function { name: Name::Fixed("Read"), function };
            vec![Stmt::Do(vec![local_function]), local(Name::Fixed("F"), closure)]
        });
        assert_eq!(
            text,
            "do\n\t@native\n\tlocal function Read(A: number): number\n\t\treturn A\n\tend\nend\nlocal F = @native function(A: number): number\n\treturn A\nend\n"
        );
    }

    #[test]
    fn a_cast_holds_its_whole_operand() {
        let text = printed(|ast| {
            let sum = ast.cast(ast.add(ast.fixed("A"), ast.fixed("B")), "number");
            let negated = ast.cast(ast.not(ast.fixed("A")), "boolean");
            let name = ast.cast(ast.fixed("A"), "any");
            vec![local(Name::Fixed("X"), sum), local(Name::Fixed("Y"), negated), local(Name::Fixed("Z"), name)]
        });
        assert_eq!(text, "local X = (A + B) :: number\nlocal Y = (not A) :: boolean\nlocal Z = A :: any\n");
    }

    #[test]
    fn a_function_with_no_return_type_prints_none() {
        let text = printed(|ast| {
            let closure = ast.function(Compile::Interpreted, Vec::new(), None, Vec::new());
            let function = Function::new(Compile::Interpreted, Vec::new(), None, Vec::new());
            let local_function = Stmt::Function { name: Name::Fixed("F"), function };
            vec![local_function, local(Name::Fixed("G"), closure)]
        });
        assert_eq!(text, "local function F()\nend\nlocal G = function()\nend\n");
    }

    #[test]
    fn strings_escape_quotes_backslashes_and_control_characters() {
        let text = printed(|ast| vec![local(Name::Fixed("S"), ast.string("a\"b\\c\n\r\t\0\u{1}\u{7F} é"))]);
        assert_eq!(text, concat!(r#"local S = "a\"b\\c\n\r\t\x00\x01\x7F é""#, "\n"));
    }

    #[test]
    fn methods_and_fields_print_on_their_object() {
        let text = printed(|ast| {
            let handle = ast.method(ast.field(ast.fixed("EVENTS"), "Hit"), "Handle", [ast.fixed("Handler"), ast.nil()]);
            vec![ast.run(handle)]
        });
        assert_eq!(text, "EVENTS.Hit:Handle(Handler, nil)\n");
    }

    #[test]
    fn a_vararg_follows_the_parameters() {
        let text = printed(|_| {
            let parameters = vec![TypedName::new(Name::Fixed("A"), "number")];
            let with = Function::new(Compile::Interpreted, parameters, None, Vec::new()).with_vararg();
            let alone = Function::new(Compile::Interpreted, Vec::new(), None, Vec::new()).with_vararg();
            vec![
                Stmt::Function { name: Name::Fixed("F"), function: with },
                Stmt::Function { name: Name::Fixed("G"), function: alone },
            ]
        });
        assert_eq!(
            text,
            "local function F(A: number, ...: any)
end
local function G(...: any)
end
"
        );
    }

    #[test]
    fn call_statements_print_on_one_line_or_an_argument_to_a_line() {
        let text = printed(|ast| {
            let one = ast.invoke("F", [ast.number(1), ast.number(2)]);
            let many = ast.method(ast.fixed("O"), "M", [ast.number(1), ast.number(2)]);
            let none = ast.invoke("G", []);
            vec![
                ast.run(one),
                ast.call_statement(many, CallStyle::ArgumentPerLine),
                ast.call_statement(none, CallStyle::ArgumentPerLine),
            ]
        });
        assert_eq!(
            text,
            "F(1, 2)
O:M(
	1,
	2
)
G()
"
        );
    }

    #[test]
    fn declarations_and_compound_assignments_print() {
        let text = printed(|ast| {
            vec![
                Stmt::Declare(vec![
                    Declaration::typed(Name::Fixed("A"), "number"),
                    Declaration::untyped(Name::Fixed("B")),
                ]),
                increase(ast.fixed("A"), ast.number(1)),
                decrease(ast.fixed("A"), ast.number(2)),
                scale(ast.fixed("A"), ast.number(3)),
            ]
        });
        assert_eq!(
            text,
            "local A: number, B
A += 1
A -= 2
A *= 3
"
        );
    }
}
