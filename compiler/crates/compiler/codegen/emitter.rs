//! What one module's generation shares, and the state of the function being generated.
//!
//! The module's state is which runtime pieces its code used (`pieces`).
//!
//! A function's state is its temporary names, which node values are bound to which Luau
//! names, and every field read it emitted. When the function is done, `hoist` turns each
//! field read repeated in one scope into a local, so `Item.Position.X` is looked up once.

use std::cell::{Cell, RefCell};

use super::pieces::{Piece, Pieces};
use crate::layout::{Layout, PathId};
use crate::luau::{Ast, Block, Expr, ExprId, Name, Stmt, local};
use crate::schema::Schema;

/// Where a node's value comes from in the function being generated.
#[derive(Debug, Clone, Copy)]
pub enum Base<'a> {
    /// The node is the function's parameters: each field is a parameter of its own name.
    Parameters,
    /// The node is the value of this local.
    Local(Name<'a>),
    /// The node is the value of this expression, such as a parameter cast to what it holds.
    Value(ExprId),
    /// The node is the item at `position` of the column in this local: a field of an item of
    /// a list held as columns.
    Column { column: Name<'a>, position: Name<'a> },
}

#[derive(Debug, Clone, Copy)]
struct FieldRead {
    path: PathId,
    expr: ExprId,
    scope: u32,
    hoisted: bool,
}

#[derive(Debug, Clone, Copy)]
struct Scope {
    parent: Option<u32>,
    base: PathId,
}

// The state is in cells because generation builds nested expressions through shared
// references (`ast.add(ast.number(1), emitter.read(path))`), as the syntax tree does.
pub struct Emitter<'e, 'a> {
    pub schema: &'a Schema<'a>,
    pub layout: &'e Layout<'a>,
    pub ast: &'e Ast<'a>,
    pieces: Cell<Pieces>,
    temporaries: Cell<u32>,
    bases: RefCell<Vec<(PathId, Base<'a>)>>,
    reads: RefCell<Vec<FieldRead>>,
    scopes: RefCell<Vec<Scope>>,
    current: Cell<Option<u32>>,
}

impl<'e, 'a> Emitter<'e, 'a> {
    pub fn new(schema: &'a Schema<'a>, layout: &'e Layout<'a>, ast: &'e Ast<'a>) -> Emitter<'e, 'a> {
        Emitter {
            schema,
            layout,
            ast,
            pieces: Cell::default(),
            temporaries: Cell::new(0),
            bases: RefCell::default(),
            reads: RefCell::default(),
            scopes: RefCell::default(),
            current: Cell::new(None),
        }
    }

    /// A new temporary name, numbered within the function. The letter only helps a person
    /// reading the generated code.
    pub fn temp(&self, letter: char) -> Name<'a> {
        let next = self.temporaries.get() + 1;
        self.temporaries.set(next);
        Name::Temp(letter, next)
    }

    pub fn fixed(&self, name: &'a str) -> ExprId {
        self.ast.fixed(name)
    }

    /// The runtime's `piece`, which the module now declares.
    pub fn piece(&self, piece: Piece) -> ExprId {
        self.pieces.set(self.pieces.get().with(piece));
        self.ast.fixed(piece.name())
    }

    /// A call of the runtime's function `piece`.
    pub fn call(&self, piece: Piece, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        self.ast.call(self.piece(piece), arguments)
    }

    /// The runtime pieces the module's code used so far.
    pub fn used(&self) -> Pieces {
        self.pieces.get()
    }

    pub fn begin_function(&self) {
        self.temporaries.set(0);
        self.bases.borrow_mut().clear();
        self.reads.borrow_mut().clear();
        self.scopes.borrow_mut().clear();
        self.current.set(None);
    }

    /// From now on the value at `path` is `base`; a later binding of the same path wins.
    pub fn bind(&self, path: PathId, base: Base<'a>) {
        self.bases.borrow_mut().push((path, base));
    }

    fn base(&self, path: PathId) -> Option<Base<'a>> {
        self.bases.borrow().iter().rev().find(|(bound, _)| *bound == path).map(|(_, base)| *base)
    }

    /// The expression for the value at `path`: a bound local, a parameter, or a field of its
    /// parent's value.
    pub fn read(&self, path: PathId) -> ExprId {
        match self.base(path) {
            Some(Base::Local(name)) => return self.ast.name(name),
            Some(Base::Value(value)) => return value,
            Some(Base::Column { column, position }) => {
                let expr = self.ast.index(self.ast.name(column), self.ast.name(position));
                return self.record(path, expr);
            }
            Some(Base::Parameters) | None => {}
        }
        let step = self.layout.path(path);
        let (Some(parent), Some(field)) = (step.parent, step.field) else {
            panic!("path {path:?} is a node's value with nothing bound to it");
        };
        if let Some(Base::Parameters) = self.base(parent) {
            return self.ast.name(Name::Field(field));
        }
        let object = self.read(parent);
        let expr = self.ast.field(object, field);
        self.record(path, expr)
    }

    /// Notes a read of the value at `path`, for `hoist`.
    fn record(&self, path: PathId, expr: ExprId) -> ExprId {
        if let Some(scope) = self.current.get() {
            self.reads.borrow_mut().push(FieldRead { path, expr, scope, hoisted: false });
        }
        expr
    }

    /// Emits a block that reads the node whose value is `base`. The block starts with a slot
    /// that `hoist` fills with the locals for field reads repeated inside it.
    pub fn scope(&self, base: PathId, emit: impl FnOnce() -> Block<'a>) -> Block<'a> {
        let slot = self.scopes.borrow().len() as u32;
        let parent = self.current.get();
        self.scopes.borrow_mut().push(Scope { parent, base });
        self.current.set(Some(slot));
        let mut block = vec![Stmt::Slot(slot)];
        block.extend(emit());
        self.current.set(parent);
        block
    }

    fn is_within(&self, mut path: PathId, ancestor: PathId) -> bool {
        loop {
            if path == ancestor {
                return true;
            }
            match self.layout.path(path).parent {
                Some(parent) => path = parent,
                None => return false,
            }
        }
    }

    fn depth(&self, mut path: PathId) -> usize {
        let mut depth = 0;
        while let Some(parent) = self.layout.path(path).parent {
            path = parent;
            depth += 1;
        }
        depth
    }

    /// The outermost scope a read can move up to: it stops at a scope whose node the read's
    /// path passes through, since that node's value only exists inside it.
    fn owner(&self, read: &FieldRead) -> u32 {
        let scopes = self.scopes.borrow();
        let mut owner = read.scope;
        let mut passed = read.scope;
        while let Some(parent) = scopes[passed as usize].parent {
            let inner_base = scopes[passed as usize].base;
            let blocks = inner_base != read.path && self.is_within(read.path, inner_base);
            if blocks || !self.is_within(read.path, scopes[parent as usize].base) {
                break;
            }
            owner = parent;
            passed = parent;
        }
        owner
    }

    /// Replaces each field read made twice or more in one scope with a local declared at the
    /// top of that scope, shallow paths first so deeper ones can use them.
    pub fn hoist(&self, body: &mut Block<'a>) {
        let scope_count = self.scopes.borrow().len();
        let mut filled: Vec<Block<'a>> = vec![Vec::new(); scope_count];
        let owners: Vec<u32> = self.reads.borrow().iter().map(|read| self.owner(read)).collect();
        for scope in 0..scope_count as u32 {
            let mut paths: Vec<PathId> = Vec::new();
            for (read, owner) in self.reads.borrow().iter().zip(&owners) {
                if *owner == scope && !read.hoisted && !paths.contains(&read.path) {
                    paths.push(read.path);
                }
            }
            paths.sort_by_key(|path| self.depth(*path));
            for path in paths {
                let uses: Vec<usize> = (0..owners.len())
                    .filter(|index| {
                        let read = self.reads.borrow()[*index];
                        owners[*index] == scope && !read.hoisted && read.path == path
                    })
                    .collect();
                if uses.len() < 2 {
                    continue;
                }
                let name = self.temp('R');
                let first = self.reads.borrow()[uses[0]].expr;
                let definition = self.ast.push(self.ast.get(first));
                for index in uses {
                    let mut reads = self.reads.borrow_mut();
                    reads[index].hoisted = true;
                    self.ast.replace(reads[index].expr, Expr::Name(name));
                }
                filled[scope as usize].push(local(name, definition));
            }
        }
        fill_slots(body, &mut filled);
    }
}

fn fill_slots<'a>(block: &mut Block<'a>, filled: &mut [Block<'a>]) {
    let mut index = 0;
    while index < block.len() {
        if let Stmt::Slot(slot) = block[index] {
            let statements = std::mem::take(&mut filled[slot as usize]);
            let count = statements.len();
            block.splice(index..=index, statements);
            index += count;
            continue;
        }
        match &mut block[index] {
            Stmt::If(branches, otherwise) => {
                for (_, body) in branches.iter_mut() {
                    fill_slots(body, filled);
                }
                if let Some(body) = otherwise {
                    fill_slots(body, filled);
                }
            }
            Stmt::While(_, body) | Stmt::For(_, _, _, body) | Stmt::ForIn(_, _, body) | Stmt::Do(body) => {
                fill_slots(body, filled);
            }
            Stmt::Function { body, .. } => fill_slots(body, filled),
            Stmt::Local(..)
            | Stmt::Locals(..)
            | Stmt::Declare(..)
            | Stmt::Assign(..)
            | Stmt::Compound(..)
            | Stmt::Call(..)
            | Stmt::CallLines(..)
            | Stmt::Return(..)
            | Stmt::Break
            | Stmt::TypeAlias { .. }
            | Stmt::Verbatim(..)
            | Stmt::Blank
            | Stmt::Slot(..) => {}
        }
        index += 1;
    }
}
