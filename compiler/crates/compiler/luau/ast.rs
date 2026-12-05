//! The Luau syntax tree the generator builds. Expressions live in one arena and are named
//! by `ExprId`; statements own their blocks.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use crate::ids::id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Name<'a> {
    /// Written as it is: `Cursor`, `buffer.readu32`.
    Fixed(&'a str),
    /// The local holding a message's field, named after it unless the name is taken
    /// (`OwnNames`).
    Field(&'a str),
    /// A name made up from a declaration's and kept in the arena, such as `WriteHit`, printed
    /// as spelled unless the name is taken (`OwnNames`).
    Symbol(u32),
    /// A function's numbered temporary, such as `V3`, or a head word's local named by the word,
    /// such as `W0` (`Emitter::temp` keeps the two apart).
    Temp(char, u32),
}

/// A Luau type, as source text.
pub type TypeText<'a> = Cow<'a, str>;

id! {
    /// An expression in the arena.
    ExprId,
    /// A function in the arena's functions.
    FunctionId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    Lt,
    Le,
    Gt,
    Eq,
    Ne,
    Add,
    Sub,
    Mul,
    FloorDiv,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Or => "or",
            BinOp::And => "and",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Eq => "==",
            BinOp::Ne => "~=",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::FloorDiv => "//",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr<'a> {
    Name(Name<'a>),
    Field(ExprId, &'a str),
    Index(ExprId, ExprId),
    Call(Call<'a>),
    Number(f64),
    Hex(u64),
    Str(Cow<'a, str>),
    Nil,
    Bool(bool),
    Vararg,
    Binary(BinOp, ExprId, ExprId),
    Not(ExprId),
    Length(ExprId),
    /// An if-expression, printed `if condition then <then> else <otherwise>`.
    If {
        condition: ExprId,
        then: ExprId,
        otherwise: ExprId,
    },
    Table(Range<u32>, TableStyle),
    Cast(ExprId, TypeText<'a>),
    Function(FunctionId),
}

/// A call of a function value, or of a method of an object.
#[derive(Debug, Clone, PartialEq)]
pub enum Call<'a> {
    Function { callee: ExprId, arguments: Range<u32> },
    Method { object: ExprId, method: &'a str, arguments: Range<u32> },
}

impl Call<'_> {
    /// The range of the arena's lists that holds the arguments.
    pub fn arguments(&self) -> &Range<u32> {
        match self {
            Call::Function { arguments, .. } | Call::Method { arguments, .. } => arguments,
        }
    }
}

/// How a call statement is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallStyle {
    OneLine,
    /// Each argument on its own line.
    ArgumentPerLine,
}

/// An operator of a compound assignment: `target += value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompoundOp {
    Add,
    Sub,
    Mul,
}

impl CompoundOp {
    pub fn symbol(self) -> &'static str {
        match self {
            CompoundOp::Add => "+=",
            CompoundOp::Sub => "-=",
            CompoundOp::Mul => "*=",
        }
    }
}

/// How a table constructor is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableStyle {
    OneLine,
    EntryPerLine,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry<'a> {
    pub key: Option<Cow<'a, str>>,
    pub value: ExprId,
}

/// A name with its type: a function's parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedName<'a> {
    pub name: Name<'a>,
    pub ty: TypeText<'a>,
}

impl<'a> TypedName<'a> {
    pub fn new(name: Name<'a>, ty: impl Into<TypeText<'a>>) -> TypedName<'a> {
        TypedName { name, ty: ty.into() }
    }
}

/// A local declared with no value, with its type if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration<'a> {
    pub name: Name<'a>,
    pub ty: Option<TypeText<'a>>,
}

impl<'a> Declaration<'a> {
    pub fn typed(name: Name<'a>, ty: impl Into<TypeText<'a>>) -> Declaration<'a> {
        Declaration { name, ty: Some(ty.into()) }
    }

    pub fn untyped(name: Name<'a>) -> Declaration<'a> {
        Declaration { name, ty: None }
    }
}

/// How Luau runs a function. Once a module marks any function `@native`, it runs every
/// function it does not mark in the interpreter, its top level included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compile {
    /// Compiled to machine code at `require`, printed with `@native`: for the functions every
    /// message passes through.
    Native,
    /// Left as bytecode: setup, error paths and thin wrappers, which native code would only
    /// make larger and slower to load.
    Interpreted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Function<'a> {
    pub compile: Compile,
    pub parameters: Vec<TypedName<'a>>,
    /// Whether it takes `...: any` after its parameters.
    pub vararg: bool,
    /// The return type; `None` leaves it to Luau to infer.
    pub returns: Option<TypeText<'a>>,
    pub body: Block<'a>,
}

impl<'a> Function<'a> {
    pub fn new(
        compile: Compile,
        parameters: Vec<TypedName<'a>>,
        returns: Option<TypeText<'a>>,
        body: Block<'a>,
    ) -> Function<'a> {
        Function { compile, parameters, vararg: false, returns, body }
    }

    /// The function with `...: any` after its parameters.
    pub fn with_vararg(mut self) -> Function<'a> {
        self.vararg = true;
        self
    }
}

pub type Block<'a> = Vec<Stmt<'a>>;

/// What a type alias stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeBody<'a> {
    /// A type printed on the alias's line.
    Inline(TypeText<'a>),
    /// A table type, a field to a line.
    Fields(Vec<TypeField<'a>>),
}

/// A field of a table type: `name: ty`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeField<'a> {
    pub name: Cow<'a, str>,
    pub ty: TypeText<'a>,
}

/// One test of an `if` and the block it runs: `if condition then body` or
/// `elseif condition then body`.
#[derive(Debug, Clone, PartialEq)]
pub struct Branch<'a> {
    pub condition: ExprId,
    pub body: Block<'a>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt<'a> {
    /// `local name: ty = value`, with no type when `ty` is `None`.
    Local {
        name: Name<'a>,
        ty: Option<TypeText<'a>>,
        value: ExprId,
    },
    /// `local a, b: T = f()`: several results of one value, each of type `ty`.
    Locals {
        names: Vec<Name<'a>>,
        ty: Option<TypeText<'a>>,
        value: ExprId,
    },
    /// `local a: A, b`, with no values.
    Declare(Vec<Declaration<'a>>),
    Assign(Vec<ExprId>, Vec<ExprId>),
    /// `target += value`.
    Compound(ExprId, CompoundOp, ExprId),
    /// A call whose results are dropped.
    Call {
        call: Call<'a>,
        style: CallStyle,
    },
    /// `if`, then an `elseif` for each later branch, then `else otherwise` if there is one.
    If {
        branches: Vec<Branch<'a>>,
        otherwise: Option<Block<'a>>,
    },
    While {
        condition: ExprId,
        body: Block<'a>,
    },
    /// `for variable = from, to do body end`.
    For {
        variable: Name<'a>,
        from: ExprId,
        to: ExprId,
        body: Block<'a>,
    },
    /// `for names in values do body end`.
    ForIn {
        names: Vec<Name<'a>>,
        values: Vec<ExprId>,
        body: Block<'a>,
    },
    Do(Block<'a>),
    Return(Vec<ExprId>),
    Break,
    /// `local function name(...)`.
    Function {
        name: Name<'a>,
        function: Function<'a>,
    },
    TypeAlias {
        name: Cow<'a, str>,
        generics: &'static str,
        body: TypeBody<'a>,
    },
    /// Luau source printed as it is.
    Verbatim(Cow<'a, str>),
    Blank,
    /// Where `Emitter::hoist` puts a scope's hoisted locals; prints nothing.
    Slot(u32),
}

/// Builds the tree. It takes `&self`, so nested builds such as
/// `ast.add(ast.number(1), ast.fixed("X"))` borrow it once each; `finish` gives the arena to
/// the printer.
#[derive(Debug, Default)]
pub struct Ast<'a> {
    exprs: RefCell<Vec<Expr<'a>>>,
    lists: RefCell<Vec<ExprId>>,
    entries: RefCell<Vec<Entry<'a>>>,
    functions: RefCell<Vec<Function<'a>>>,
    symbols: RefCell<Vec<String>>,
    symbol_ids: RefCell<HashMap<(&'static str, String), u32>>,
}

/// The finished expressions, lists, table entries, functions and symbols.
#[derive(Debug, Default)]
pub struct Arena<'a> {
    pub exprs: Vec<Expr<'a>>,
    pub lists: Vec<ExprId>,
    pub entries: Vec<Entry<'a>>,
    pub functions: Vec<Function<'a>>,
    pub symbols: Vec<String>,
}

impl<'a> Arena<'a> {
    pub fn expr(&self, id: ExprId) -> &Expr<'a> {
        &self.exprs[id.index()]
    }

    pub fn list(&self, range: &Range<u32>) -> &[ExprId] {
        &self.lists[range.start as usize..range.end as usize]
    }

    pub fn entries(&self, range: &Range<u32>) -> &[Entry<'a>] {
        &self.entries[range.start as usize..range.end as usize]
    }

    pub fn function_at(&self, id: FunctionId) -> &Function<'a> {
        &self.functions[id.index()]
    }
}

impl<'a> Ast<'a> {
    /// Empties the tree for a fresh build, keeping the memory it has grown and the names it
    /// holds. Every expression id it gave out is meaningless afterwards.
    pub fn clear(&mut self) {
        self.exprs.get_mut().clear();
        self.lists.get_mut().clear();
        self.entries.get_mut().clear();
        self.functions.get_mut().clear();
    }

    pub fn finish(self) -> Arena<'a> {
        Arena {
            exprs: self.exprs.into_inner(),
            lists: self.lists.into_inner(),
            entries: self.entries.into_inner(),
            functions: self.functions.into_inner(),
            symbols: self.symbols.into_inner(),
        }
    }

    /// Whether code has asked for the symbol of `kind` spelled `text`, so whether something uses
    /// it. Symbols outlive `clear`, so this counts what a cleared tree asked for too.
    pub fn has_symbol(&self, kind: &'static str, text: String) -> bool {
        self.symbol_ids.borrow().contains_key(&(kind, text))
    }

    /// The name `text`, for what `kind` says it names, such as `"writer"`: kept once however
    /// often it is asked for. Two kinds spelled alike are two names, printed apart.
    pub fn symbol(&self, kind: &'static str, text: String) -> Name<'a> {
        let key = (kind, text);
        if let Some(id) = self.symbol_ids.borrow().get(&key) {
            return Name::Symbol(*id);
        }
        let mut symbols = self.symbols.borrow_mut();
        let id = symbols.len() as u32;
        symbols.push(key.1.clone());
        self.symbol_ids.borrow_mut().insert(key, id);
        Name::Symbol(id)
    }

    pub fn expr(&self, id: ExprId) -> Expr<'a> {
        self.exprs.borrow()[id.index()].clone()
    }

    /// The arguments of a call, as `Call` holds them.
    pub fn list(&self, range: &Range<u32>) -> Vec<ExprId> {
        self.lists.borrow()[range.start as usize..range.end as usize].to_vec()
    }

    /// The entries of a table, as `Expr::Table` holds them.
    pub fn entries(&self, range: &Range<u32>) -> Vec<Entry<'a>> {
        self.entries.borrow()[range.start as usize..range.end as usize].to_vec()
    }

    /// The function `Expr::Function` names.
    pub fn function_at(&self, id: FunctionId) -> Function<'a> {
        self.functions.borrow()[id.index()].clone()
    }

    /// A name as it is spelled, for messages: an own name may print otherwise (`OwnNames`).
    pub fn name_text(&self, name: Name<'a>) -> String {
        match name {
            Name::Fixed(text) | Name::Field(text) => text.to_string(),
            Name::Symbol(id) => self.symbols.borrow()[id as usize].clone(),
            Name::Temp(letter, number) => format!("{letter}{number}"),
        }
    }

    /// Makes every use of `id` print as `expr`.
    pub fn replace(&self, id: ExprId, expr: Expr<'a>) {
        self.exprs.borrow_mut()[id.index()] = expr;
    }

    pub fn push(&self, expr: Expr<'a>) -> ExprId {
        ExprId::push(&mut self.exprs.borrow_mut(), expr)
    }

    fn push_list(&self, items: impl IntoIterator<Item = ExprId>) -> Range<u32> {
        let mut lists = self.lists.borrow_mut();
        let start = lists.len() as u32;
        lists.extend(items);
        start..lists.len() as u32
    }

    pub fn name(&self, name: Name<'a>) -> ExprId {
        self.push(Expr::Name(name))
    }

    pub fn fixed(&self, name: &'a str) -> ExprId {
        self.push(Expr::Name(Name::Fixed(name)))
    }

    pub fn field(&self, object: ExprId, field: &'a str) -> ExprId {
        self.push(Expr::Field(object, field))
    }

    pub fn index(&self, object: ExprId, key: ExprId) -> ExprId {
        self.push(Expr::Index(object, key))
    }

    pub fn call(&self, callee: ExprId, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        let arguments = self.push_list(arguments);
        self.push(Expr::Call(Call::Function { callee, arguments }))
    }

    /// A call of a global or builtin by name.
    pub fn invoke(&self, global: &'a str, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        let callee = self.fixed(global);
        self.call(callee, arguments)
    }

    pub fn method(&self, object: ExprId, method: &'a str, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        let arguments = self.push_list(arguments);
        self.push(Expr::Call(Call::Method { object, method, arguments }))
    }

    pub fn number(&self, value: impl Into<f64>) -> ExprId {
        self.push(Expr::Number(value.into()))
    }

    pub fn hex(&self, value: u64) -> ExprId {
        self.push(Expr::Hex(value))
    }

    pub fn string(&self, text: impl Into<Cow<'a, str>>) -> ExprId {
        self.push(Expr::Str(text.into()))
    }

    pub fn nil(&self) -> ExprId {
        self.push(Expr::Nil)
    }

    pub fn boolean(&self, value: bool) -> ExprId {
        self.push(Expr::Bool(value))
    }

    pub fn vararg(&self) -> ExprId {
        self.push(Expr::Vararg)
    }

    pub fn binary(&self, op: BinOp, left: ExprId, right: ExprId) -> ExprId {
        self.push(Expr::Binary(op, left, right))
    }

    pub fn add(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Add, left, right)
    }

    pub fn sub(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Sub, left, right)
    }

    /// `left * right`; a factor of 1 is left out, which Luau's compiler does not do for a variable.
    pub fn mul(&self, left: ExprId, right: ExprId) -> ExprId {
        let is_one = |id: ExprId| self.expr(id) == Expr::Number(1.0);
        if is_one(right) {
            left
        } else if is_one(left) {
            right
        } else {
            self.binary(BinOp::Mul, left, right)
        }
    }

    pub fn floor_div(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::FloorDiv, left, right)
    }

    pub fn gt(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Gt, left, right)
    }

    pub fn lt(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Lt, left, right)
    }

    pub fn le(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Le, left, right)
    }

    pub fn eq(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Eq, left, right)
    }

    pub fn ne(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Ne, left, right)
    }

    pub fn or(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Or, left, right)
    }

    pub fn not(&self, inner: ExprId) -> ExprId {
        self.push(Expr::Not(inner))
    }

    pub fn length(&self, inner: ExprId) -> ExprId {
        self.push(Expr::Length(inner))
    }

    pub fn if_else(&self, condition: ExprId, then: ExprId, otherwise: ExprId) -> ExprId {
        self.push(Expr::If { condition, then, otherwise })
    }

    pub fn cast(&self, inner: ExprId, ty: impl Into<TypeText<'a>>) -> ExprId {
        self.push(Expr::Cast(inner, ty.into()))
    }

    pub fn table(&self, entries: impl IntoIterator<Item = Entry<'a>>, style: TableStyle) -> ExprId {
        let mut table = self.entries.borrow_mut();
        let start = table.len() as u32;
        table.extend(entries);
        let range = start..table.len() as u32;
        self.push(Expr::Table(range, style))
    }

    pub fn function(
        &self,
        compile: Compile,
        parameters: Vec<TypedName<'a>>,
        returns: Option<TypeText<'a>>,
        body: Block<'a>,
    ) -> ExprId {
        self.function_value(Function::new(compile, parameters, returns, body))
    }

    /// A function expression.
    pub fn function_value(&self, function: Function<'a>) -> ExprId {
        let id = FunctionId::push(&mut self.functions.borrow_mut(), function);
        self.push(Expr::Function(id))
    }

    /// A statement that runs `call` and drops its results, on one line.
    pub fn run(&self, call: ExprId) -> Stmt<'a> {
        self.call_statement(call, CallStyle::OneLine)
    }

    /// A statement that runs `call`, which must be one built by `call`, `invoke` or `method`.
    pub fn call_statement(&self, call: ExprId, style: CallStyle) -> Stmt<'a> {
        let Expr::Call(call) = self.expr(call) else {
            panic!("only a call can be run as a statement");
        };
        Stmt::Call { call, style }
    }

    /// `base + offset`, written `base - x` for a negative offset and `base` for zero.
    pub fn plus(&self, base: ExprId, offset: f64) -> ExprId {
        self.minus(base, -offset)
    }

    /// `base - offset`, written `base + x` for a negative offset and `base` for zero.
    pub fn minus(&self, base: ExprId, offset: f64) -> ExprId {
        if offset == 0.0 {
            base
        } else if offset < 0.0 {
            let offset = self.number(-offset);
            self.add(base, offset)
        } else {
            let offset = self.number(offset);
            self.sub(base, offset)
        }
    }

    /// `body` with each of `declared` declared where `body` first assigns it, as a statement of
    /// the block itself: `local V: number = value` in place of `V = value`. A name `body` assigns
    /// only inside a nested block, or never, is declared first, with no value.
    pub fn declare_where_assigned(&self, declared: Vec<Declaration<'a>>, body: Block<'a>) -> Block<'a> {
        let mut waiting = declared;
        let mut placed = Vec::with_capacity(body.len());
        for statement in body {
            let first = match &statement {
                Stmt::Assign(targets, values) if targets.len() == 1 && values.len() == 1 => {
                    match self.expr(targets[0]) {
                        Expr::Name(name) => waiting.iter().position(|declaration| declaration.name == name),
                        _ => None,
                    }
                }
                _ => None,
            };
            match (first, statement) {
                (Some(at), Stmt::Assign(_, values)) => {
                    let Declaration { name, ty } = waiting.remove(at);
                    placed.push(Stmt::Local { name, ty, value: values[0] });
                }
                (_, statement) => placed.push(statement),
            }
        }
        if waiting.is_empty() {
            return placed;
        }
        let mut out = vec![Stmt::Declare(waiting)];
        out.extend(placed);
        out
    }

    /// The terms added left to right; 0 for none.
    pub fn sum(&self, terms: impl IntoIterator<Item = ExprId>) -> ExprId {
        terms.into_iter().reduce(|total, term| self.add(total, term)).unwrap_or_else(|| self.number(0))
    }
}

/// `local name = value`.
pub fn local<'a>(name: Name<'a>, value: ExprId) -> Stmt<'a> {
    Stmt::Local { name, ty: None, value }
}

/// `local name: ty = value`.
pub fn typed_local<'a>(name: Name<'a>, ty: impl Into<TypeText<'a>>, value: ExprId) -> Stmt<'a> {
    Stmt::Local { name, ty: Some(ty.into()), value }
}

/// `target = value`.
pub fn assign<'a>(target: ExprId, value: ExprId) -> Stmt<'a> {
    Stmt::Assign(vec![target], vec![value])
}

/// `if condition then body end`.
pub fn when<'a>(condition: ExprId, body: Block<'a>) -> Stmt<'a> {
    Stmt::If { branches: vec![Branch { condition, body }], otherwise: None }
}

/// `if condition then body else otherwise end`.
pub fn when_else<'a>(condition: ExprId, body: Block<'a>, otherwise: Block<'a>) -> Stmt<'a> {
    Stmt::If { branches: vec![Branch { condition, body }], otherwise: Some(otherwise) }
}

/// `target += by`.
pub fn increase<'a>(target: ExprId, by: ExprId) -> Stmt<'a> {
    Stmt::Compound(target, CompoundOp::Add, by)
}

/// `target -= by`.
pub fn decrease<'a>(target: ExprId, by: ExprId) -> Stmt<'a> {
    Stmt::Compound(target, CompoundOp::Sub, by)
}

/// `target *= by`.
pub fn scale<'a>(target: ExprId, by: ExprId) -> Stmt<'a> {
    Stmt::Compound(target, CompoundOp::Mul, by)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_starts_the_tree_again_and_keeps_its_names() {
        let mut ast = Ast::default();
        let kept = ast.symbol("test", "Kept".into());
        ast.add(ast.number(1), ast.name(kept));
        ast.clear();
        assert_eq!(ast.number(3), ExprId(0), "the first expression after a clear is the first in the tree");
        assert_eq!(ast.symbol("test", "Kept".into()), kept, "a name keeps its id across a clear");
        let arena = ast.finish();
        assert_eq!(arena.exprs, [Expr::Number(3.0)]);
        assert_eq!(arena.symbols, ["Kept"]);
    }
}
