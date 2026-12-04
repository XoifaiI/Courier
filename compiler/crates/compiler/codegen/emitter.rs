//! What one module's generation shares, and the state of the function being generated.
//!
//! The module's state is which runtime pieces its code used (`pieces`).
//!
//! A function's state is its temporary names, where each node's value comes from (its
//! `Binding`), and every field read it emitted. When the function is done, `hoist` turns each
//! field read repeated in one scope into a local, so `Item.Position.X` is looked up once.

use std::cell::{Cell, RefCell};

use super::pieces::{Piece, Pieces};
use crate::layout::{Layout, PathId};
use crate::luau::{Ast, Block, Branch, Expr, ExprId, Name, Stmt, local};
use crate::schema::Schema;

/// The kinds of local a head keeps its words in. They are named by the word or offset they
/// hold (`A0`, `W3`, `M1`, `O8`) rather than numbered, so `Emitter::temp` never hands out their
/// letters.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WordLocal {
    /// A word as read from the stream: `A<word>`.
    Raw,
    /// A word of the head moved down to the cursor's bit: `W<word>`.
    Shifted,
    /// A word being written, scaled to its place: `M<word, in turn>`.
    Scaled,
    /// The shift for the leaves at an offset in a word: `O<offset>`.
    OffsetShift,
}

const WORD_LETTERS: [char; 4] =
    [WordLocal::Raw.letter(), WordLocal::Scaled.letter(), WordLocal::OffsetShift.letter(), WordLocal::Shifted.letter()];

impl WordLocal {
    const fn letter(self) -> char {
        match self {
            WordLocal::Raw => 'A',
            WordLocal::Shifted => 'W',
            WordLocal::Scaled => 'M',
            WordLocal::OffsetShift => 'O',
        }
    }

    /// The local of this kind for `index`: a word number, or an offset for `OffsetShift`.
    pub(crate) fn name<'a>(self, index: u32) -> Name<'a> {
        Name::Temp(self.letter(), index)
    }
}

/// Where a node's value comes from in the function being generated.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Binding<'a> {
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

/// A field read the function emitted: the value it reads, its expression, and the scope it is
/// in. `hoisted` once a local stands in for it.
#[derive(Debug, Clone, Copy)]
struct FieldRead {
    path: PathId,
    expr: ExprId,
    scope: u32,
    hoisted: bool,
}

/// A block that reads the node whose value is `base`, inside its `parent`.
#[derive(Debug, Clone, Copy)]
struct Scope {
    parent: Option<u32>,
    base: PathId,
}

/// The state of generating one module and, within it, the function being generated.
///
/// The state is in cells because generation builds nested expressions through shared
/// references (`ast.add(ast.number(1), emitter.read(path))`), as the syntax tree does.
pub(crate) struct Emitter<'e, 'a> {
    pub schema: &'a Schema<'a>,
    pub layout: &'e Layout<'a>,
    pub ast: &'e Ast<'a>,
    /// The runtime pieces the module's code used so far.
    pieces: Cell<Pieces>,
    /// How many temporary names the function has made.
    temporaries: Cell<u32>,
    /// The bindings made in the function, in order; the last for a path wins.
    bindings: RefCell<Vec<(PathId, Binding<'a>)>>,
    /// Every field read the function emitted, for `hoist`.
    reads: RefCell<Vec<FieldRead>>,
    /// Every scope the function opened, in the order they opened, indexed by slot.
    scopes: RefCell<Vec<Scope>>,
    /// The scope being emitted, if any.
    current_scope: Cell<Option<u32>>,
}

/// Puts each scope's hoisted locals where its `Stmt::Slot` stands, in `block` and the blocks
/// inside it. The spliced statements are not searched again.
fn fill_slots<'a>(block: &mut Block<'a>, hoisted_locals: &mut [Block<'a>]) {
    let mut index = 0;
    while index < block.len() {
        if let Stmt::Slot(slot) = block[index] {
            let statements = std::mem::take(&mut hoisted_locals[slot as usize]);
            let count = statements.len();
            block.splice(index..=index, statements);
            index += count;
            continue;
        }
        match &mut block[index] {
            Stmt::If { branches, otherwise } => {
                for Branch { body, .. } in branches.iter_mut() {
                    fill_slots(body, hoisted_locals);
                }
                if let Some(body) = otherwise {
                    fill_slots(body, hoisted_locals);
                }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::ForIn { body, .. } | Stmt::Do(body) => {
                fill_slots(body, hoisted_locals);
            }
            Stmt::Function { function, .. } => fill_slots(&mut function.body, hoisted_locals),
            Stmt::Local { .. }
            | Stmt::Locals { .. }
            | Stmt::Declare(..)
            | Stmt::Assign(..)
            | Stmt::Compound(..)
            | Stmt::Call { .. }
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

impl<'e, 'a> Emitter<'e, 'a> {
    pub(crate) fn new(schema: &'a Schema<'a>, layout: &'e Layout<'a>, ast: &'e Ast<'a>) -> Emitter<'e, 'a> {
        Emitter {
            schema,
            layout,
            ast,
            pieces: Cell::default(),
            temporaries: Cell::new(0),
            bindings: RefCell::default(),
            reads: RefCell::default(),
            scopes: RefCell::default(),
            current_scope: Cell::new(None),
        }
    }

    /// A new temporary name, numbered within the function. Temporaries never meet each other,
    /// whatever their letters, and never meet the head's word locals (`WORD_LETTERS`).
    pub(crate) fn temp(&self, letter: char) -> Name<'a> {
        assert!(!WORD_LETTERS.contains(&letter), "`{letter}` names the head's word locals, not a temporary");
        let next = self.temporaries.get() + 1;
        self.temporaries.set(next);
        Name::Temp(letter, next)
    }

    /// The runtime's `piece`, which the module declares from here on.
    pub(crate) fn piece(&self, piece: Piece) -> ExprId {
        self.pieces.set(self.pieces.get().with(piece));
        self.ast.fixed(piece.name())
    }

    /// A call of the runtime's function `piece`.
    pub(crate) fn call(&self, piece: Piece, arguments: impl IntoIterator<Item = ExprId>) -> ExprId {
        self.ast.call(self.piece(piece), arguments)
    }

    /// The runtime pieces the module's code used so far.
    pub(crate) fn used_pieces(&self) -> Pieces {
        self.pieces.get()
    }

    /// Forgets the state of the function before, for the next one.
    pub(crate) fn begin_function(&self) {
        self.temporaries.set(0);
        self.bindings.borrow_mut().clear();
        self.reads.borrow_mut().clear();
        self.scopes.borrow_mut().clear();
        self.current_scope.set(None);
    }

    /// From now on the value at `path` comes from `binding`; a later binding of the same path wins.
    pub(crate) fn bind(&self, path: PathId, binding: Binding<'a>) {
        self.bindings.borrow_mut().push((path, binding));
    }

    fn binding(&self, path: PathId) -> Option<Binding<'a>> {
        self.bindings.borrow().iter().rev().find(|(bound, _)| *bound == path).map(|(_, binding)| *binding)
    }

    /// The expression for the value at `path`: a bound local, a parameter, or a field of its
    /// parent's value.
    pub(crate) fn read(&self, path: PathId) -> ExprId {
        match self.binding(path) {
            Some(Binding::Local(name)) => return self.ast.name(name),
            Some(Binding::Value(value)) => return value,
            Some(Binding::Column { column, position }) => {
                let expr = self.ast.index(self.ast.name(column), self.ast.name(position));
                return self.record(path, expr);
            }
            Some(Binding::Parameters) | None => {}
        }
        let step = self.layout.path(path);
        let (Some(parent), Some(field)) = (step.parent, step.field) else {
            panic!("path {path:?} is a node's value with nothing bound to it");
        };
        if let Some(Binding::Parameters) = self.binding(parent) {
            return self.ast.name(Name::Field(field));
        }
        let object = self.read(parent);
        let expr = self.ast.field(object, field);
        self.record(path, expr)
    }

    /// Notes a read of the value at `path`, for `hoist`.
    fn record(&self, path: PathId, expr: ExprId) -> ExprId {
        if let Some(scope) = self.current_scope.get() {
            self.reads.borrow_mut().push(FieldRead { path, expr, scope, hoisted: false });
        }
        expr
    }

    /// Emits a block that reads the node whose value is `base`. The block starts with a slot
    /// that `hoist` fills with the locals for field reads repeated inside it.
    pub(crate) fn scope(&self, base: PathId, emit: impl FnOnce() -> Block<'a>) -> Block<'a> {
        let slot = self.scopes.borrow().len() as u32;
        let parent = self.current_scope.get();
        self.scopes.borrow_mut().push(Scope { parent, base });
        self.current_scope.set(Some(slot));
        let mut block = vec![Stmt::Slot(slot)];
        block.extend(emit());
        self.current_scope.set(parent);
        block
    }

    /// Whether `path` is `ancestor` or below it.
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

    /// How many steps `path` is below its root.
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
        while let Some(parent) = scopes[owner as usize].parent {
            let inner_base = scopes[owner as usize].base;
            let blocks = inner_base != read.path && self.is_within(read.path, inner_base);
            if blocks || !self.is_within(read.path, scopes[parent as usize].base) {
                break;
            }
            owner = parent;
        }
        owner
    }

    /// Replaces each field read made twice or more in one scope with a local declared at the
    /// top of that scope, shallow paths first so deeper ones can use them.
    pub(crate) fn hoist(&self, body: &mut Block<'a>) {
        let scope_count = self.scopes.borrow().len();
        let mut hoisted_locals: Vec<Block<'a>> = vec![Vec::new(); scope_count];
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
                // The local's value is a copy of the first read's expression; every read, the
                // first included, is then replaced by the local's name.
                let definition = self.ast.push(self.ast.expr(first));
                for index in uses {
                    let mut reads = self.reads.borrow_mut();
                    reads[index].hoisted = true;
                    self.ast.replace(reads[index].expr, Expr::Name(name));
                }
                hoisted_locals[scope as usize].push(local(name, definition));
            }
        }
        fill_slots(body, &mut hoisted_locals);
    }
}
