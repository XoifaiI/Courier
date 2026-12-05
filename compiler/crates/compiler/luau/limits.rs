//! The limits the Luau compiler sets on every function, and how much of them a function uses.
//!
//! A function that needs more than `MAX_LOCALS` locals alive at once, or more than
//! `MAX_REGISTERS` registers at any statement, does not load. What counts:
//!
//! - A local holds a register from its declaration to its last use, not to the end of its
//!   block: a local nothing reads again is free. Used inside a loop it was declared outside,
//!   it lives to the end of the loop; captured by a closure, to the end of its block.
//! - A statement holds registers while it computes, above the live locals: a call's callee
//!   and arguments side by side, a table's array items sixteen at a time, and one for each
//!   level of a chain of operators, so `A + B + C + D` holds three.
//! - A local declared as a literal, such as `local HEADER_CURSOR = 0`, and never assigned to takes
//!   none: Luau folds its reads into constants at -O1 and above, whatever the debug level.
//! - A numeric or generic `for` holds three registers of its own for the whole loop.
//!
//! `check` measures a finished chunk, so a function over the limits is an error naming it,
//! rather than Luau that fails to load. `Usage::of` measures one function.
//!
//! The counts follow the Luau compiler closely but not exactly. The tests' cases were checked
//! by hand against `luau.exe` 0.748.

use super::ast::{Ast, BinOp, Block, Branch, Call, Declaration, Expr, ExprId, Function, Name, Stmt, TypedName};

/// The most locals, parameters included, a function may have alive at once.
pub const MAX_LOCALS: u32 = 200;

/// The most registers a function may use at once: its live locals and what the statement it
/// is running needs.
pub const MAX_REGISTERS: u32 = 255;

/// The array items of a table constructor are set this many at a time.
const TABLE_BATCH: u32 = 16;

/// The registers a `for` loop keeps for itself.
const LOOP_REGISTERS: u32 = 3;

/// What one function uses of the limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// The most locals alive at once, parameters included.
    pub locals: u32,
    /// The most registers in use at once.
    pub registers: u32,
}

/// A function that does not fit in the limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oversized {
    /// Its name; `None` for the chunk itself.
    pub function: Option<String>,
    pub usage: Usage,
}

/// One function, measured.
struct Measured<'a> {
    usage: Usage,
    /// The names it uses that it does not declare, for the function around it to count as
    /// captured.
    free_names: Vec<Name<'a>>,
    /// The functions inside it that do not fit.
    oversized: Vec<Oversized>,
    /// The names it assigns to that it does not declare.
    written_free: Vec<Name<'a>>,
    /// The names its verbatim text may assign to.
    text_writes: Vec<String>,
}

/// A local of the function being measured.
struct Local {
    /// The step it is declared at.
    declared: u32,
    /// The last step that reads it, or that it must live to.
    last_use: u32,
    /// How many loops were open where it was declared.
    loop_depth: usize,
    captured: bool,
    /// The name of a local declared as a constant, which takes no register if nothing assigns to it.
    constant: Option<String>,
    /// Whether the function, or one inside it, assigns to it.
    written: bool,
}

/// How a local was declared: by a statement, or by a line of a template's text, which the
/// generated code refers to by a fixed name with the same text.
enum Declared<'a> {
    Name(Name<'a>),
    Text(String),
}

impl Declared<'_> {
    fn is(&self, name: Name) -> bool {
        match (self, name) {
            (Declared::Name(declared), name) => *declared == name,
            (Declared::Text(text), Name::Fixed(fixed)) => text == fixed,
            // An own name is never printed like a template's local (`OwnNames`).
            (Declared::Text(_), Name::Field(_) | Name::Symbol(_)) => false,
            // No template declares a name shaped like a temporary, a capital letter and digits
            // (`codegen/templates`).
            (Declared::Text(_), Name::Temp(..)) => false,
        }
    }
}

/// The name a template's line declares: `local NAME ...` or `local function NAME(...)`.
fn template_local(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("local ")?;
    let rest = rest.strip_prefix("function ").unwrap_or(rest);
    let end = rest.find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'));
    let name = &rest[..end.unwrap_or(rest.len())];
    (!name.is_empty()).then_some(name)
}

/// The names a template's text may assign to: each name followed by `=` or an operator and `=`.
/// A declaration, a field and a loop variable of that name count too.
fn assigned_in_text(text: &str) -> Vec<String> {
    let is_name = |character: char| character.is_ascii_alphanumeric() || character == '_';
    let mut out = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        while let Some(start) = rest.find(is_name) {
            let after = &rest[start..];
            let end = after.find(|character: char| !is_name(character)).unwrap_or(after.len());
            let (name, tail) = after.split_at(end);
            let tail = tail.trim_start();
            let operator = tail.trim_start_matches(|character| "+-*/%^.".contains(character));
            if operator.starts_with('=') && !operator.starts_with("==") && tail.len() - operator.len() <= 2 {
                out.push(name.to_owned());
            }
            rest = tail;
        }
    }
    out
}

/// Walks one function's statements in order, giving each a step, and records when each local
/// is declared and last used and what each step needs on top of the live locals.
struct Walker<'t, 'a> {
    ast: &'t Ast<'a>,
    step: u32,
    locals: Vec<Local>,
    /// The names declared in each open block, innermost last, with their local.
    scopes: Vec<Vec<(Declared<'a>, usize)>>,
    /// The locals that live to the end of each open loop: its own variables, and those used
    /// inside it that were declared outside it, by the outermost loop they were used in.
    loop_uses: Vec<Vec<usize>>,
    /// Registers each step needs above its live locals.
    extra: Vec<u32>,
    /// The registers the open loops keep.
    loop_registers: u32,
    free_names: Vec<Name<'a>>,
    /// The names assigned to that are not this function's locals.
    written_free: Vec<Name<'a>>,
    /// The names assigned to in the verbatim text of this function and those inside it.
    text_writes: Vec<String>,
    oversized: Vec<Oversized>,
    /// The name of the next function expression: the field or key it is stored in.
    function_name: Option<String>,
}

impl<'t, 'a> Walker<'t, 'a> {
    fn new(ast: &'t Ast<'a>) -> Walker<'t, 'a> {
        Walker {
            ast,
            step: 0,
            locals: Vec::new(),
            scopes: Vec::new(),
            loop_uses: Vec::new(),
            extra: vec![0],
            loop_registers: 0,
            free_names: Vec::new(),
            written_free: Vec::new(),
            text_writes: Vec::new(),
            oversized: Vec::new(),
            function_name: None,
        }
    }

    /// The most locals alive at any step, and the most registers.
    fn usage(&self) -> Usage {
        let steps = self.step as usize + 1;
        let mut change = vec![0i64; steps + 1];
        for local in self.locals.iter().filter(|local| !self.takes_no_register(local)) {
            change[local.declared as usize] += 1;
            change[local.last_use as usize + 1] -= 1;
        }
        let (mut live, mut locals, mut registers) = (0i64, 0u32, 0u32);
        for (step, extra) in self.extra.iter().enumerate().take(steps) {
            live += change[step];
            locals = locals.max(live as u32);
            registers = registers.max(live as u32 + extra);
        }
        Usage { locals, registers }
    }

    /// Whether Luau gives a local no register: it is declared as a constant and nothing assigns to
    /// it, so every read of it is the constant.
    fn takes_no_register(&self, local: &Local) -> bool {
        let Some(name) = &local.constant else { return false };
        !local.written && !self.text_writes.contains(name)
    }

    /// Starts the next statement's step, which holds the open loops' registers.
    fn next_step(&mut self) {
        self.step += 1;
        self.extra.push(self.loop_registers);
    }

    /// Records that this step holds `registers` above the live locals.
    fn needs(&mut self, registers: u32) {
        let extra = &mut self.extra[self.step as usize];
        *extra = (*extra).max(self.loop_registers + registers);
    }

    fn open_block(&mut self) {
        self.scopes.push(Vec::new());
    }

    /// Ends the innermost block: a captured local declared in it lives to here.
    fn close_block(&mut self) {
        let closed = self.scopes.pop().expect("a block is open");
        for (_, local) in closed {
            if self.locals[local].captured {
                self.locals[local].last_use = self.locals[local].last_use.max(self.step);
            }
        }
    }

    /// Declares a local in the innermost block at this step.
    fn declare(&mut self, name: Name<'a>) {
        self.declare_as(Declared::Name(name));
    }

    fn declare_as(&mut self, declared: Declared<'a>) {
        let local = self.locals.len();
        self.locals.push(Local {
            declared: self.step,
            last_use: self.step,
            loop_depth: self.loop_uses.len(),
            captured: false,
            constant: None,
            written: false,
        });
        self.scopes.last_mut().expect("a block is open").push((declared, local));
    }

    /// The local `name` reads here: the innermost declared, as Luau scopes it.
    fn resolve(&self, name: Name<'a>) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|scope| scope.iter().rev())
            .find(|(declared, _)| declared.is(name))
            .map(|(_, local)| *local)
    }

    /// Records a read of `name`. Returns whether it is one of this function's locals.
    fn use_name(&mut self, name: Name<'a>) -> bool {
        let Some(local) = self.resolve(name) else {
            if !self.free_names.contains(&name) {
                self.free_names.push(name);
            }
            return false;
        };
        let step = self.step;
        let declared_depth = self.locals[local].loop_depth;
        self.locals[local].last_use = self.locals[local].last_use.max(step);
        if declared_depth < self.loop_uses.len() {
            self.loop_uses[declared_depth].push(local);
        }
        true
    }

    /// Measures a function inside this one, on its own, and counts what it captures.
    fn nested(&mut self, name: String, function: &Function<'a>) {
        let measured = measure(self.ast, &function.parameters, &function.body);
        if !measured.usage.fits() {
            self.oversized.push(Oversized { function: Some(name), usage: measured.usage });
        }
        self.oversized.extend(measured.oversized);
        self.capture(measured.free_names);
        for name in measured.written_free {
            self.write(name);
        }
        self.text_writes.extend(measured.text_writes);
    }

    /// Records the names a closure made here uses from outside it. Those that are this
    /// function's locals are captured; the rest pass on to the function around this one.
    fn capture(&mut self, names: Vec<Name<'a>>) {
        for name in names {
            if self.use_name(name) {
                let local = self.resolve(name).expect("a local that was just used");
                self.locals[local].captured = true;
            }
        }
    }

    /// Declares a variable of the innermost loop. It holds its register for the whole loop,
    /// read or not.
    fn declare_loop_variable(&mut self, name: Name<'a>) {
        self.declare(name);
        let local = self.locals.len() - 1;
        self.loop_uses.last_mut().expect("a loop is open").push(local);
    }

    fn open_loop(&mut self) {
        self.loop_uses.push(Vec::new());
        self.loop_registers += LOOP_REGISTERS;
    }

    /// Ends the innermost loop: what was used inside it from outside lives to here.
    fn close_loop(&mut self) {
        self.loop_registers -= LOOP_REGISTERS;
        let used = self.loop_uses.pop().expect("a loop is open");
        for local in used {
            self.locals[local].last_use = self.locals[local].last_use.max(self.step);
        }
    }

    fn block(&mut self, block: &Block<'a>) {
        for statement in block {
            self.next_step();
            self.statement(statement);
        }
    }

    fn scoped_block(&mut self, block: &Block<'a>) {
        self.open_block();
        self.block(block);
        self.close_block();
    }

    fn statement(&mut self, statement: &Stmt<'a>) {
        match statement {
            Stmt::Local { name, ty: _, value } => {
                let needed = self.value(*value);
                self.needs(needed.saturating_sub(1));
                self.declare(*name);
                if self.is_constant(*value) {
                    let local = self.locals.len() - 1;
                    self.locals[local].constant = Some(self.ast.name_text(*name));
                }
            }
            Stmt::Locals { names, ty: _, value } => {
                let needed = self.value(*value);
                self.needs(needed.saturating_sub(names.len() as u32));
                for name in names {
                    self.declare(*name);
                }
            }
            Stmt::Declare(declared) => {
                for Declaration { name, .. } in declared {
                    self.declare(*name);
                }
            }
            Stmt::Assign(targets, values) => {
                let needed = self.assignment(targets, values);
                self.needs(needed);
            }
            Stmt::Compound(target, _, value) => {
                let target_needs = self.target(*target);
                let value_needs = self.operand(*value);
                self.needs(target_needs + value_needs + 1);
            }
            Stmt::Call { call, .. } => {
                let needed = self.call(call);
                self.needs(needed);
            }
            Stmt::If { branches, otherwise } => {
                for Branch { condition, body } in branches {
                    let needed = self.value(*condition);
                    self.needs(needed);
                    self.scoped_block(body);
                }
                if let Some(body) = otherwise {
                    self.scoped_block(body);
                }
            }
            Stmt::While { condition, body } => {
                self.open_loop();
                let needed = self.value(*condition);
                self.needs(needed);
                self.scoped_block(body);
                self.close_loop();
            }
            Stmt::For { variable, from, to, body } => {
                let needed = self.value(*from).max(self.value(*to));
                self.needs(needed);
                self.open_loop();
                self.open_block();
                self.declare_loop_variable(*variable);
                self.block(body);
                self.close_block();
                self.close_loop();
            }
            Stmt::ForIn { names, values, body } => {
                let needed = self.values(values);
                self.needs(needed);
                self.open_loop();
                self.open_block();
                for name in names {
                    self.declare_loop_variable(*name);
                }
                self.block(body);
                self.close_block();
                self.close_loop();
            }
            Stmt::Do(body) => self.scoped_block(body),
            Stmt::Return(values) => {
                let needed = self.values(values);
                self.needs(needed);
            }
            Stmt::Function { name, function } => {
                self.declare(*name);
                self.nested(self.ast.name_text(*name), function);
            }
            // A template's top-level locals are taken to live to the end of the block, as
            // its functions capture them.
            Stmt::Verbatim(text) => {
                self.text_writes.extend(assigned_in_text(text));
                for name in text.lines().filter_map(template_local) {
                    let local = self.locals.len();
                    self.declare_as(Declared::Text(name.to_owned()));
                    self.locals[local].captured = true;
                }
            }
            Stmt::Break | Stmt::TypeAlias { .. } | Stmt::Blank | Stmt::Slot(_) => {}
        }
    }

    /// Whether `expr` is a constant Luau folds into the reads of a local: a literal, or one cast.
    fn is_constant(&self, expr: ExprId) -> bool {
        match self.ast.expr(expr) {
            Expr::Number(_) | Expr::Hex(_) | Expr::Str(_) | Expr::Nil | Expr::Bool(_) => true,
            Expr::Cast(inner, _) => self.is_constant(inner),
            _ => false,
        }
    }

    /// Whether `expr` is one of this function's locals.
    fn is_local(&self, expr: ExprId) -> bool {
        matches!(self.ast.expr(expr), Expr::Name(name) if self.resolve(name).is_some())
    }

    /// Registers to compute `values` into consecutive registers, as a call's arguments or a
    /// multiple assignment's values are.
    fn values(&mut self, values: &[ExprId]) -> u32 {
        let mut needed = values.len() as u32;
        for (index, value) in values.iter().enumerate() {
            let value_needs = self.value(*value);
            needed = needed.max(index as u32 + value_needs);
        }
        needed
    }

    /// Registers an assignment holds; a function assigned is named after its target.
    fn assignment(&mut self, targets: &[ExprId], values: &[ExprId]) -> u32 {
        if let ([target], [value]) = (targets, values)
            && matches!(self.ast.expr(*value), Expr::Function(_))
        {
            self.function_name = Some(self.target_text(*target));
        }
        match (targets, values) {
            // A local takes the value straight into its own register.
            ([target], [value]) if self.is_local(*target) => {
                self.target(*target);
                self.value(*value).saturating_sub(1)
            }
            _ => {
                let target_needs: u32 = targets.iter().map(|target| self.target(*target)).sum();
                target_needs + self.values(values)
            }
        }
    }

    /// Records an assignment to `name`: to a local of this function, or to a name from outside it.
    fn write(&mut self, name: Name<'a>) {
        match self.resolve(name) {
            Some(local) => self.locals[local].written = true,
            None if !self.written_free.contains(&name) => self.written_free.push(name),
            None => {}
        }
    }

    /// Registers held to assign to `target`: a field's object, an index's object and key.
    fn target(&mut self, target: ExprId) -> u32 {
        match self.ast.expr(target) {
            Expr::Name(name) => {
                self.use_name(name);
                self.write(name);
                0
            }
            Expr::Field(object, _) => self.operand(object),
            Expr::Index(object, key) => self.operand(object) + self.operand(key),
            Expr::Call(_)
            | Expr::Number(_)
            | Expr::Hex(_)
            | Expr::Str(_)
            | Expr::Nil
            | Expr::Bool(_)
            | Expr::Vararg
            | Expr::Binary(..)
            | Expr::Not(_)
            | Expr::Length(_)
            | Expr::If { .. }
            | Expr::Table(..)
            | Expr::Cast(..)
            | Expr::Function(_) => panic!("only a name, a field or an index can be assigned to"),
        }
    }

    /// How an assignment's target reads, to name the function stored in it.
    fn target_text(&self, target: ExprId) -> String {
        match self.ast.expr(target) {
            Expr::Name(name) => self.ast.name_text(name),
            Expr::Field(object, field) => format!("{}.{field}", self.target_text(object)),
            Expr::Index(object, _) => format!("{}[]", self.target_text(object)),
            Expr::Call(_)
            | Expr::Number(_)
            | Expr::Hex(_)
            | Expr::Str(_)
            | Expr::Nil
            | Expr::Bool(_)
            | Expr::Vararg
            | Expr::Binary(..)
            | Expr::Not(_)
            | Expr::Length(_)
            | Expr::If { .. }
            | Expr::Table(..)
            | Expr::Cast(..)
            | Expr::Function(_) => "a function expression".into(),
        }
    }

    /// Registers held while `expr` is an operand: none for a local or a constant number,
    /// else what computing it into a register needs.
    fn operand(&mut self, expr: ExprId) -> u32 {
        match self.ast.expr(expr) {
            Expr::Name(name) if self.resolve(name).is_some() => {
                self.use_name(name);
                0
            }
            Expr::Number(_) | Expr::Hex(_) => 0,
            _ => self.value(expr),
        }
    }

    /// Registers to compute `expr` into a register of its own, that one included.
    fn value(&mut self, expr: ExprId) -> u32 {
        match self.ast.expr(expr) {
            Expr::Name(name) => {
                self.use_name(name);
                1
            }
            Expr::Number(_) | Expr::Hex(_) | Expr::Str(_) | Expr::Nil | Expr::Bool(_) | Expr::Vararg => 1,
            Expr::Field(object, _) => 1 + self.operand(object),
            Expr::Index(object, key) => {
                let object_needs = self.operand(object);
                let key_needs = self.operand(key);
                1 + object_needs.max(object_needs.min(1) + key_needs)
            }
            Expr::Call(call) => self.call(&call),
            Expr::Binary(op, left, right) => self.binary(op, left, right),
            Expr::Not(inner) | Expr::Length(inner) => 1 + self.operand(inner),
            Expr::Cast(inner, _) => self.value(inner),
            Expr::If { condition, then, otherwise } => {
                let condition_needs = self.operand(condition);
                let then_needs = self.value(then);
                let otherwise_needs = self.value(otherwise);
                1 + condition_needs.max(then_needs).max(otherwise_needs)
            }
            Expr::Table(entries, _) => {
                let entries = self.ast.entries(&entries);
                let mut keyed = 0;
                let mut items = Vec::new();
                for entry in &entries {
                    match &entry.key {
                        Some(key) => {
                            if matches!(self.ast.expr(entry.value), Expr::Function(_)) {
                                self.function_name = Some(key.to_string());
                            }
                            keyed = keyed.max(self.operand(entry.value));
                        }
                        None => items.push(entry.value),
                    }
                }
                let mut batch = 0;
                for chunk in items.chunks(TABLE_BATCH as usize) {
                    batch = batch.max(self.values(chunk));
                }
                1 + keyed.max(batch)
            }
            Expr::Function(id) => {
                let function = self.ast.function_at(id);
                let name = self.function_name.take().unwrap_or_else(|| "a function expression".into());
                self.nested(name, &function);
                1
            }
        }
    }

    /// Registers a call needs: its callee or object, then its arguments in consecutive registers.
    /// A method call holds one more for the object it passes as the first argument.
    fn call(&mut self, call: &Call<'a>) -> u32 {
        let arguments = self.ast.list(call.arguments());
        match call {
            Call::Function { callee, .. } => {
                let callee_needs = self.value(*callee);
                callee_needs.max(1 + self.values(&arguments))
            }
            Call::Method { object, .. } => {
                let object_needs = self.value(*object);
                object_needs.max(2 + self.values(&arguments))
            }
        }
    }

    /// Each level of a chain of operators holds its left side in a register while the right
    /// side is computed.
    fn binary(&mut self, op: BinOp, left: ExprId, right: ExprId) -> u32 {
        let left_needs = self.operand(left);
        let right_needs = self.operand(right);
        let left_held = left_needs.min(1);
        match op {
            BinOp::And | BinOp::Or => 1 + left_needs.max(right_needs),
            BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Eq
            | BinOp::Ne
            | BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::FloorDiv => 1 + left_needs.max(left_held + right_needs),
        }
    }
}

/// Measures one function on its own. Its parameters are its first locals; a vararg is not one.
fn measure<'a>(ast: &Ast<'a>, parameters: &[TypedName<'a>], body: &Block<'a>) -> Measured<'a> {
    let mut walker = Walker::new(ast);
    walker.open_block();
    for parameter in parameters {
        walker.declare(parameter.name);
    }
    walker.block(body);
    walker.close_block();
    Measured {
        usage: walker.usage(),
        free_names: walker.free_names,
        oversized: walker.oversized,
        written_free: walker.written_free,
        text_writes: walker.text_writes,
    }
}

impl Usage {
    /// What a function with these parameters and body uses. Functions inside it are
    /// measured on their own.
    pub fn of<'a>(ast: &Ast<'a>, parameters: &[TypedName<'a>], body: &Block<'a>) -> Usage {
        measure(ast, parameters, body).usage
    }

    /// Whether the function loads.
    pub fn fits(self) -> bool {
        self.locals <= MAX_LOCALS && self.registers <= MAX_REGISTERS
    }
}

/// Every function of a chunk that does not load, the chunk itself first. A function in an
/// expression is named by the field or key it is stored in.
pub fn check<'a>(ast: &Ast<'a>, chunk: &Block<'a>) -> Vec<Oversized> {
    let measured = measure(ast, &[], chunk);
    let mut found = Vec::new();
    if !measured.usage.fits() {
        found.push(Oversized { function: None, usage: measured.usage });
    }
    found.extend(measured.oversized);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::luau::{Compile, Entry, TableStyle, assign, increase, local};

    fn parameter(name: &'static str) -> TypedName<'static> {
        TypedName::new(Name::Fixed(name), "number")
    }

    /// `local A0 = X + 0 ... local A{count-1} = X + count-1`.
    fn locals<'a>(ast: &Ast<'a>, count: u32) -> Block<'a> {
        (0..count).map(|index| local(Name::Temp('A', index), ast.add(ast.fixed("X"), ast.number(index)))).collect()
    }

    fn names(ast: &Ast, count: u32) -> Vec<ExprId> {
        (0..count).map(|index| ast.name(Name::Temp('A', index))).collect()
    }

    #[test]
    fn a_template_local_is_read_as_a_local() {
        let ast = Ast::default();
        let template = "local HEADER = 20\nlocal function Overflow(Stream: buffer)\n\treturn Stream\nend\n";
        let sum = ast.add(ast.fixed("HEADER"), ast.add(ast.fixed("HEADER"), ast.fixed("HEADER")));
        let body = vec![Stmt::Verbatim(template.into()), local(Name::Temp('A', 0), sum)];
        // The two template locals and A0, and one register for the sum: a global HEADER would
        // take a register of its own at each read.
        let usage = Usage::of(&ast, &[], &body);
        assert_eq!(usage, Usage { locals: 3, registers: 4 }, "HEADER is the template's local");
    }

    #[test]
    fn template_lines_name_what_they_declare() {
        assert_eq!(template_local("local HEADER = 20"), Some("HEADER"));
        assert_eq!(template_local("local READ_PAD: number = 8"), Some("READ_PAD"));
        assert_eq!(template_local("local function Overflow(Stream: Stream, ...: any)"), Some("Overflow"));
        assert_eq!(template_local("\tlocal Inner = 1"), None);
        assert_eq!(template_local("type function PickCall(Union: type)"), None);
    }

    // The cases below were checked by hand against what `luau.exe` 0.748 loads and refuses.

    #[test]
    fn locals_that_die_early_free_their_registers() {
        let ast = Ast::default();
        let mut body = Vec::new();
        for index in 0..300 {
            body.push(local(Name::Temp('A', index), ast.add(ast.fixed("X"), ast.number(index))));
            body.push(ast.run(ast.invoke("print", [ast.name(Name::Temp('A', index))])));
        }
        assert!(Usage::of(&ast, &[parameter("X")], &body).fits());
    }

    #[test]
    fn locals_alive_at_once_are_limited() {
        let ast = Ast::default();
        let mut body = locals(&ast, 210);
        body.push(Stmt::Return(vec![ast.sum(names(&ast, 210))]));
        let usage = Usage::of(&ast, &[parameter("X")], &body);
        assert!(usage.locals > MAX_LOCALS);
        assert!(!usage.fits());
    }

    #[test]
    fn a_call_with_too_many_arguments_does_not_fit() {
        let ast = Ast::default();
        let arguments: Vec<ExprId> = (0..260).map(|index| ast.number(index)).collect();
        let body = vec![Stmt::Return(vec![ast.invoke("G", arguments)])];
        let usage = Usage::of(&ast, &[], &body);
        assert!(usage.registers > MAX_REGISTERS);
    }

    #[test]
    fn live_locals_and_a_call_share_the_registers() {
        let ast = Ast::default();
        let mut body = locals(&ast, 150);
        let arguments: Vec<ExprId> = (0..110).map(|index| ast.add(ast.fixed("X"), ast.number(index))).collect();
        body.push(ast.run(ast.invoke("print", arguments)));
        body.push(Stmt::Return(vec![ast.sum(names(&ast, 150))]));
        assert!(!Usage::of(&ast, &[parameter("X")], &body).fits());

        let ast = Ast::default();
        let mut body = locals(&ast, 150);
        body.push(ast.run(ast.invoke("print", (0..60).map(|index| ast.number(index)))));
        body.push(Stmt::Return(vec![ast.name(Name::Temp('A', 0))]));
        assert!(Usage::of(&ast, &[parameter("X")], &body).fits());
    }

    #[test]
    fn a_long_chain_of_operators_holds_a_register_per_level() {
        let ast = Ast::default();
        let mut body = locals(&ast, 150);
        body.push(Stmt::Return(vec![ast.sum(names(&ast, 150))]));
        let usage = Usage::of(&ast, &[parameter("X")], &body);
        assert!(usage.registers >= 150 + 149);
    }

    #[test]
    fn large_tables_are_filled_a_batch_at_a_time() {
        let ast = Ast::default();
        let items = (0..400).map(|index| Entry { key: None, value: ast.add(ast.fixed("X"), ast.number(index)) });
        let body = vec![Stmt::Return(vec![ast.table(items, TableStyle::OneLine)])];
        assert!(Usage::of(&ast, &[parameter("X")], &body).fits());
    }

    #[test]
    fn a_local_used_in_a_loop_lives_through_it() {
        let ast = Ast::default();
        let body = vec![
            local(Name::Fixed("A"), ast.fixed("X")),
            Stmt::For {
                variable: Name::Fixed("I"),
                from: ast.number(1),
                to: ast.number(10),
                body: vec![ast.run(ast.invoke("print", [ast.fixed("A")])), local(Name::Fixed("B"), ast.fixed("X"))],
            },
        ];
        let usage = Usage::of(&ast, &[parameter("X")], &body);
        // X, A, I and B are alive together in the loop's body.
        assert_eq!(usage.locals, 4);
    }

    #[test]
    fn the_module_and_each_function_are_checked() {
        let ast = Ast::default();
        let mut inner = locals(&ast, 210);
        inner.push(Stmt::Return(vec![ast.sum(names(&ast, 210))]));
        let function = Function::new(Compile::Interpreted, vec![parameter("X")], Some("number".into()), inner);
        let chunk = vec![Stmt::Function { name: Name::Fixed("Big"), function }];
        let found = check(&ast, &chunk);
        assert_eq!(found.iter().map(|oversized| oversized.function.as_deref()).collect::<Vec<_>>(), [Some("Big")]);
    }
    /// 250 constants `C0..`, then a table that each is stored in, then the table returned.
    fn constants_stored_in_a_table<'a>(ast: &Ast<'a>, constant: impl Fn(u32) -> ExprId) -> Block<'a> {
        let mut body: Block<'a> = (0..250).map(|index| local(Name::Temp('C', index), constant(index))).collect();
        body.push(local(Name::Fixed("T"), ast.table([], TableStyle::OneLine)));
        for index in 0..250 {
            let slot = ast.index(ast.fixed("T"), ast.number(index));
            body.push(assign(slot, ast.name(Name::Temp('C', index))));
        }
        body.push(Stmt::Return(vec![ast.fixed("T")]));
        body
    }

    /// `statement` placed before the return of `constants_stored_in_a_table`.
    fn with_before_return<'a>(mut body: Block<'a>, statement: Stmt<'a>) -> Block<'a> {
        let last = body.pop().expect("the return");
        body.push(statement);
        body.push(last);
        body
    }

    // Checked against luau-compile 0.748 at -O2 and -g1: a local that is declared as a constant and never
    // assigned to takes no register, so 250 of them all alive at once fit; at -O0 they would not.
    #[test]
    fn a_constant_nothing_assigns_to_takes_no_register() {
        let ast = Ast::default();
        let literals: [&dyn Fn(u32) -> ExprId; 6] = [
            &|index| ast.number(index),
            &|index| ast.hex(u64::from(index)),
            &|index| ast.string(format!("s{index}")),
            &|_| ast.boolean(true),
            &|_| ast.nil(),
            &|index| ast.cast(ast.number(index), "number"),
        ];
        for literal in literals {
            let body = constants_stored_in_a_table(&ast, literal);
            assert_eq!(Usage::of(&ast, &[parameter("X")], &body).locals, 1);
        }
    }

    #[test]
    fn a_local_with_a_value_that_is_not_a_constant_takes_a_register() {
        let ast = Ast::default();
        let body = constants_stored_in_a_table(&ast, |index| ast.add(ast.fixed("X"), ast.number(index)));
        assert!(!Usage::of(&ast, &[parameter("X")], &body).fits());
    }

    #[test]
    fn a_constant_that_is_assigned_to_takes_a_register() {
        let ast = Ast::default();
        let body = constants_stored_in_a_table(&ast, |index| ast.number(index));
        let set = assign(ast.name(Name::Temp('C', 7)), ast.number(1));
        assert_eq!(Usage::of(&ast, &[parameter("X")], &with_before_return(body.clone(), set)).locals, 2);
        let add = increase(ast.name(Name::Temp('C', 7)), ast.number(1));
        assert_eq!(Usage::of(&ast, &[parameter("X")], &with_before_return(body, add)).locals, 2);
    }

    #[test]
    fn a_constant_assigned_to_inside_a_function_takes_a_register() {
        let ast = Ast::default();
        let body = constants_stored_in_a_table(&ast, |index| ast.number(index));
        let set = assign(ast.name(Name::Temp('C', 7)), ast.number(1));
        let function = Function::new(Compile::Interpreted, Vec::new(), None, vec![set]);
        let body = with_before_return(body, Stmt::Function { name: Name::Fixed("Set"), function });
        assert_eq!(Usage::of(&ast, &[parameter("X")], &body).locals, 3);
    }

    #[test]
    fn a_constant_a_template_may_assign_to_takes_a_register() {
        let ast = Ast::default();
        let body = constants_stored_in_a_table(&ast, |index| ast.number(index));
        for text in ["C7 = 1\n", "\tC7 += 1\n", "\tC7 ..= \"x\"\n", "local function Set()\n\tC7 //= 2\nend\n"] {
            let body = with_before_return(body.clone(), Stmt::Verbatim(text.into()));
            assert!(Usage::of(&ast, &[parameter("X")], &body).locals >= 2, "{text}");
        }
        let compared = Stmt::Verbatim("if C7 == 1 and C7 ~= 2 and C7 <= 3 then\nend\n".into());
        let body = with_before_return(body, compared);
        assert_eq!(Usage::of(&ast, &[parameter("X")], &body).locals, 1, "comparisons assign nothing");
    }

    #[test]
    fn the_names_a_text_assigns_to() {
        assert_eq!(assigned_in_text("A = 1\nB += 2\nC ..= \"x\"\nD == 3\nE ~= 4\nF <= 5\n"), ["A", "B", "C"]);
        assert_eq!(assigned_in_text("local G = 1\nT.H = 2\nfor I = 1, 2 do\n"), ["G", "H", "I"]);
    }
}
