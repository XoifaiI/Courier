//! The Luau syntax tree the generator builds. Expressions live in one arena and are named
//! by `ExprId`; statements own their blocks.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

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
    /// A function's numbered temporary, such as `V3`.
    Temp(char, u32),
}

pub type TypeText<'a> = Cow<'a, str>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExprId(u32);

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
    Call(ExprId, Range<u32>),
    Method(ExprId, &'a str, Range<u32>),
    Number(f64),
    Hex(u64),
    Str(Cow<'a, str>),
    Nil,
    Bool(bool),
    Vararg,
    Binary(BinOp, ExprId, ExprId),
    Not(ExprId),
    Length(ExprId),
    /// `if condition then then else otherwise`.
    If {
        condition: ExprId,
        then: ExprId,
        otherwise: ExprId,
    },
    Table(Range<u32>, TableStyle),
    Cast(ExprId, TypeText<'a>),
    /// An index into the arena's functions.
    Function(u32),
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

/// A name with its type: a function's parameter, or a local declared without a value.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedName<'a> {
    pub name: Name<'a>,
    pub ty: TypeText<'a>,
}

impl<'a> TypedName<'a> {
    pub fn new(name: Name<'a>, ty: impl Into<TypeText<'a>>) -> TypedName<'a> {
        TypedName { name, ty: ty.into() }
    }

    pub fn vararg() -> TypedName<'a> {
        TypedName { name: Name::Fixed("..."), ty: Cow::Borrowed("any") }
    }

    pub fn is_vararg(&self) -> bool {
        self.name == Name::Fixed("...")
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
    /// The return type; `None` leaves it to Luau to infer.
    pub returns: Option<TypeText<'a>>,
    pub body: Block<'a>,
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
    Local {
        name: Name<'a>,
        ty: Option<TypeText<'a>>,
        value: Option<ExprId>,
    },
    /// `local a, b: T = f()`: several results of one value, each of type `ty`.
    Locals {
        names: Vec<Name<'a>>,
        ty: Option<TypeText<'a>>,
        value: ExprId,
    },
    /// `local a: A, b: B`, with no values.
    Declare(Vec<TypedName<'a>>),
    Assign(Vec<ExprId>, Vec<ExprId>),
    Compound(ExprId, BinOp, ExprId),
    Call(ExprId),
    /// A call with each argument on its own line.
    CallLines(ExprId),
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
    Function {
        compile: Compile,
        name: Name<'a>,
        parameters: Vec<TypedName<'a>>,
        /// As `Function::returns`.
        returns: Option<TypeText<'a>>,
        body: Block<'a>,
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
        &self.exprs[id.0 as usize]
    }

    pub fn list(&self, range: &Range<u32>) -> &[ExprId] {
        &self.lists[range.start as usize..range.end as usize]
    }

    pub fn entries(&self, range: &Range<u32>) -> &[Entry<'a>] {
        &self.entries[range.start as usize..range.end as usize]
    }

    pub fn function_at(&self, index: u32) -> &Function<'a> {
        &self.functions[index as usize]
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

    /// The name `text`, for what `kind` says it names, such as `"writer"`: kept once however
    /// often it is asked for. Two kinds spelled alike are two names, printed apart.
    /// Whether code asked for the symbol of `kind` spelled `text`: whether anything uses it.
    pub fn has_symbol(&self, kind: &'static str, text: String) -> bool {
        self.symbol_ids.borrow().contains_key(&(kind, text))
    }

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
        self.exprs.borrow()[id.0 as usize].clone()
    }

    /// The arguments of a call, as `Expr::Call` and `Expr::Method` hold them.
    pub fn list(&self, range: &Range<u32>) -> Vec<ExprId> {
        self.lists.borrow()[range.start as usize..range.end as usize].to_vec()
    }

    /// The entries of a table, as `Expr::Table` holds them.
    pub fn entries(&self, range: &Range<u32>) -> Vec<Entry<'a>> {
        self.entries.borrow()[range.start as usize..range.end as usize].to_vec()
    }

    /// The function `Expr::Function` names.
    pub fn function_at(&self, index: u32) -> Function<'a> {
        self.functions.borrow()[index as usize].clone()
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
        self.exprs.borrow_mut()[id.0 as usize] = expr;
    }

    pub fn push(&self, expr: Expr<'a>) -> ExprId {
        let mut exprs = self.exprs.borrow_mut();
        exprs.push(expr);
        ExprId(exprs.len() as u32 - 1)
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
        self.push(Expr::Call(callee, arguments))
    }

    /// A call of a global or builtin by name.
    pub fn invoke(&self, global: &'a str, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        let callee = self.fixed(global);
        self.call(callee, arguments)
    }

    pub fn method(&self, object: ExprId, method: &'a str, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        let arguments = self.push_list(arguments);
        self.push(Expr::Method(object, method, arguments))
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

    pub fn mul(&self, left: ExprId, right: ExprId) -> ExprId {
        self.binary(BinOp::Mul, left, right)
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
        drop(table);
        self.push(Expr::Table(range, style))
    }

    pub fn function(
        &self,
        compile: Compile,
        parameters: Vec<TypedName<'a>>,
        returns: Option<TypeText<'a>>,
        body: Block<'a>,
    ) -> ExprId {
        let mut functions = self.functions.borrow_mut();
        functions.push(Function { compile, parameters, returns, body });
        let index = functions.len() as u32 - 1;
        drop(functions);
        self.push(Expr::Function(index))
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

    /// The terms added left to right; 0 for none.
    pub fn sum(&self, terms: impl IntoIterator<Item = ExprId>) -> ExprId {
        terms.into_iter().reduce(|total, term| self.add(total, term)).unwrap_or_else(|| self.number(0))
    }
}

pub fn local<'a>(name: Name<'a>, value: ExprId) -> Stmt<'a> {
    Stmt::Local { name, ty: None, value: Some(value) }
}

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
    Stmt::Compound(target, BinOp::Add, by)
}

/// `target -= by`.
pub fn decrease<'a>(target: ExprId, by: ExprId) -> Stmt<'a> {
    Stmt::Compound(target, BinOp::Sub, by)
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
