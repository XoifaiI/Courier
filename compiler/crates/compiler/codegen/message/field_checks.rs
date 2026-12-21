//! Field checks (`@utf8`, `@finite`): the Luau that tests the values of checked fields, walking
//! each value by its schema type as a handler sees it. A writer runs the tests on its arguments
//! before it writes anything, and raises an error on the first that fails; a reader runs them on
//! a message it has read, before it keeps a delta's values or delivers, and refuses the frame.
//! The bytes sent are the same with or without a check, so a field with none costs nothing.
//!
//! For `f32` on write, a value must stay below `F32_LIMIT` because Luau holds numbers as `f64`
//! and a larger finite `f64` (such as `1e39`) would round to `f32` infinity on the wire. For
//! `f64`, decoded `f32`, and `Vector3` (whose axes are `f32` natively, so the sum of axes never
//! overflows `f64`), `x * 0 ~= 0` (and `(v.X + v.Y + v.Z) * 0 ~= 0`) rejects NaN and both
//! infinities in a single branch with no `math.abs` calls.

use super::read::Reader;
use crate::codegen::emitter::{Binding, Emitter};
use crate::layout::PathId;
use crate::luau::builtins::{ABS, UTF8_LEN};
use crate::luau::{Ast, Block, Branch, Expr, ExprId, Stmt, local, typed_local, when};
use crate::schema::{Field, FieldChecks, ListForm, StructId, Type, TypeId, UNION_TAG};

/// The smallest magnitude an f32 rounds to infinity: halfway between the largest f32 and 2^128.
const F32_LIMIT: f64 = 340_282_356_779_733_661_637_539_395_458_142_568_448.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckSide {
    Write,
    Read,
}

/// Whether unconditionally checked top-level struct fields bind their locals back into the
/// emitter so the writer reuses them without a second table lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckBinding {
    None,
    TopLevel(PathId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    NotUtf8,
    NotFinite,
}

impl Failure {
    pub(super) fn message(self, place: &str) -> String {
        match self {
            Failure::NotUtf8 => format!("Courier: {place} must be UTF-8"),
            Failure::NotFinite => format!("Courier: {place} must be a finite number, not NaN or infinity"),
        }
    }
}

/// The tests over `values`, one for each of `fields`, of the fields that are checked. On read,
/// a freshly built struct literal (`Expr::Table`) is checked directly from its entry locals
/// before allocating the table; other compound expressions are bound once so they are not
/// evaluated twice. `on_failure` makes what runs when a test fails, from the failed value's
/// place, which starts with `owner`.
pub(super) fn check_fields<'a>(
    emitter: &Emitter<'_, 'a>,
    side: CheckSide,
    binding: CheckBinding,
    owner: &str,
    fields: &'a [Field<'a>],
    values: &mut [ExprId],
    on_failure: &dyn Fn(Failure, &str) -> Block<'a>,
) -> Block<'a> {
    assert_eq!(fields.len(), values.len(), "a value for each field");
    let walk = Walk { emitter, side, on_failure };
    let mut out = Vec::new();
    for (field, value) in fields.iter().zip(values.iter_mut()) {
        if !emitter.schema.is_checked(field) {
            continue;
        }
        let field_binding = match binding {
            CheckBinding::TopLevel(parent) => CheckBinding::TopLevel(emitter.layout.child(parent, &field.name)),
            CheckBinding::None => CheckBinding::None,
        };
        let inline_struct = matches!(emitter.schema.ty(field.ty), Type::Struct(_))
            && matches!(emitter.ast.expr(*value), Expr::Table(..));
        if !inline_struct {
            *value = named(emitter, field.ty, *value, 'C', &mut out);
        }
        walk.value(field.ty, field.checks, field_binding, *value, &format!("{owner}.{}", field.name), &mut out);
    }
    out
}

struct Walk<'w, 'e, 'a> {
    emitter: &'w Emitter<'e, 'a>,
    side: CheckSide,
    on_failure: &'w dyn Fn(Failure, &str) -> Block<'a>,
}

impl<'a> Walk<'_, '_, 'a> {
    fn has_tests(&self, ty: TypeId, checks: FieldChecks) -> bool {
        !checks.is_none() || self.emitter.schema.holds_checks(ty)
    }

    /// `checks` propagate down through optionals and lists; struct and variant fields bring their own.
    fn value(
        &self,
        ty: TypeId,
        checks: FieldChecks,
        binding: CheckBinding,
        value: ExprId,
        place: &str,
        out: &mut Block<'a>,
    ) {
        let (schema, ast) = (self.emitter.schema, self.emitter.ast);
        match *schema.ty(ty) {
            Type::Optional(inner) => {
                let mut tests = Vec::new();
                self.value(inner, checks, CheckBinding::None, value, place, &mut tests);
                out.push(when(ast.ne(value, ast.nil()), tests));
            }
            Type::Array { element, form: ListForm::Columns { deep, .. }, .. } => {
                let Type::Struct(id) = *schema.ty(element) else { panic!("a @soa list holds structs") };
                self.check_columns(id, deep, value, &format!("{place}[]"), out);
            }
            Type::Array { element, .. } => self.items(element, checks, value, &format!("{place}[]"), out),
            Type::Map { value: entry, .. } => {
                let item = self.emitter.temp('V');
                let mut tests = Vec::new();
                self.value(
                    entry,
                    FieldChecks::default(),
                    CheckBinding::None,
                    ast.name(item),
                    &format!("{place}[]"),
                    &mut tests,
                );
                let key = self.emitter.temp('K');
                out.push(Stmt::ForIn { names: vec![key, item], values: vec![value], body: tests });
            }
            Type::Struct(id) => self.fields(&schema.structure(id).fields, binding, value, place, out),
            Type::Union(id) => {
                let mut branches = Vec::new();
                for variant in &schema.union(id).variants {
                    if variant.fields.iter().any(|field| schema.is_checked(field)) {
                        let mut tests = Vec::new();
                        self.fields(&variant.fields, CheckBinding::None, value, place, &mut tests);
                        let is_variant = ast.eq(ast.field(value, UNION_TAG), ast.string(variant.name.as_ref()));
                        branches.push(Branch { condition: is_variant, body: tests });
                    }
                }
                out.push(Stmt::If { branches, otherwise: None });
            }
            Type::String(_) if checks.utf8 => {
                let invalid = ast.eq(ast.invoke(UTF8_LEN, [value]), ast.nil());
                out.push(when(invalid, (self.on_failure)(Failure::NotUtf8, place)));
            }
            Type::Real { wide: false } if checks.finite && self.side == CheckSide::Write => {
                // On write, an f64 above F32_LIMIT is finite in Luau but rounds to f32 infinity.
                let finite = below(ast, value, ast.number(F32_LIMIT));
                out.push(when(ast.not(finite), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::Real { .. } if checks.finite => {
                out.push(when(non_finite_sum(ast, value), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::RealVector if checks.finite => {
                // Vector3 axes are f32, so their sum in f64 is at most ~1e39 (never overflows f64).
                let sum = ast.add(ast.add(ast.field(value, "X"), ast.field(value, "Y")), ast.field(value, "Z"));
                out.push(when(non_finite_sum(ast, sum), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::RealVec2 if checks.finite => {
                let sum = ast.add(ast.field(value, "X"), ast.field(value, "Y"));
                out.push(when(non_finite_sum(ast, sum), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::Bool
            | Type::Int { .. }
            | Type::Float { .. }
            | Type::Vector { .. }
            | Type::Vec2 { .. }
            | Type::Real { .. }
            | Type::RealVector
            | Type::RealVec2
            | Type::Rotation { .. }
            | Type::Unit { .. }
            | Type::CFrame { .. }
            | Type::Enum(_)
            | Type::String(_)
            | Type::Ascii(_)
            | Type::Buffer(_)
            | Type::Instance { .. }
            | Type::Handle => {}
        }
    }

    fn items(&self, element: TypeId, checks: FieldChecks, list: ExprId, place: &str, out: &mut Block<'a>) {
        if !self.has_tests(element, checks) {
            return;
        }
        let ast = self.emitter.ast;
        let mut block = Vec::new();
        let list = named_untyped(self.emitter, list, 'L', &mut block);
        let (position, item) = (self.emitter.temp('I'), self.emitter.temp('V'));
        let mut tests = vec![local(item, ast.index(list, ast.name(position)))];
        self.value(element, checks, CheckBinding::None, ast.name(item), place, &mut tests);
        block.push(Stmt::For { variable: position, from: ast.number(1), to: ast.length(list), body: tests });
        out.push(if block.len() == 1 { block.remove(0) } else { Stmt::Do(block) });
    }

    fn check_columns(&self, id: StructId, deep: bool, value: ExprId, place: &str, out: &mut Block<'a>) {
        let (schema, ast) = (self.emitter.schema, self.emitter.ast);
        for field in &schema.structure(id).fields {
            if !schema.is_checked(field) {
                continue;
            }
            let column = ast.field(value, &field.name);
            let field_place = format!("{place}.{}", field.name);
            match *schema.ty(field.ty) {
                Type::Struct(nested) if deep => self.check_columns(nested, true, column, &field_place, out),
                _ => self.items(field.ty, field.checks, column, &field_place, out),
            }
        }
    }

    fn fields(&self, fields: &'a [Field<'a>], binding: CheckBinding, value: ExprId, place: &str, out: &mut Block<'a>) {
        let ast = self.emitter.ast;
        // On read, check unallocated struct literal entries directly before table allocation.
        if let Expr::Table(entries, _) = ast.expr(value) {
            let entries = ast.entries(&entries);
            for field in fields {
                if !self.emitter.schema.is_checked(field) {
                    continue;
                }
                let entry_expr = entries
                    .iter()
                    .find(|entry| entry.key.as_deref() == Some(field.name.as_ref()))
                    .expect("a struct literal holds every field of its struct")
                    .value;
                let checked_expr = if matches!(self.emitter.schema.ty(field.ty), Type::Struct(_))
                    && matches!(ast.expr(entry_expr), Expr::Table(..))
                {
                    entry_expr
                } else {
                    hoist_entry(self.emitter, field.ty, entry_expr, out)
                };
                self.value(
                    field.ty,
                    field.checks,
                    CheckBinding::None,
                    checked_expr,
                    &format!("{place}.{}", field.name),
                    out,
                );
            }
            return;
        }
        for field in fields {
            if !self.emitter.schema.is_checked(field) {
                continue;
            }
            let field_binding = match binding {
                CheckBinding::TopLevel(parent) => {
                    CheckBinding::TopLevel(self.emitter.layout.child(parent, &field.name))
                }
                CheckBinding::None => CheckBinding::None,
            };
            let field_value = named(self.emitter, field.ty, ast.field(value, &field.name), 'F', out);
            if let (CheckBinding::TopLevel(path), Expr::Name(local_name)) = (field_binding, ast.expr(field_value)) {
                self.emitter.bind(path, Binding::Local(local_name));
            }
            self.value(field.ty, field.checks, field_binding, field_value, &format!("{place}.{}", field.name), out);
        }
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// The tests over a message's `values`, one for each of `fields`, which run `refuse` when
    /// one fails; none in a reader that does not check values. `values` becomes the locals the
    /// values were bound to.
    pub(super) fn refuse_failed_checks(
        &self,
        fields: &'a [Field<'a>],
        values: &mut [ExprId],
        refuse: &dyn Fn() -> Block<'a>,
    ) -> Block<'a> {
        if !self.checks_values() {
            return Vec::new();
        }
        check_fields(self.emitter, CheckSide::Read, CheckBinding::None, "", fields, values, &|_, _| refuse())
    }
}

fn check_local_type(emitter: &Emitter<'_, '_>, ty: TypeId) -> Option<&'static str> {
    match *emitter.schema.ty(ty) {
        Type::RealVector | Type::RealVec2 => Some("Vector3"),
        Type::Real { .. } => Some("number"),
        _ => None,
    }
}

fn named<'a>(emitter: &Emitter<'_, 'a>, ty: TypeId, value: ExprId, letter: char, out: &mut Block<'a>) -> ExprId {
    if let Expr::Name(_) = emitter.ast.expr(value) {
        return value;
    }
    let name = emitter.temp(letter);
    let decl = match check_local_type(emitter, ty) {
        Some(ty_name) => typed_local(name, ty_name, value),
        None => local(name, value),
    };
    out.push(decl);
    emitter.ast.name(name)
}

fn named_untyped<'a>(emitter: &Emitter<'_, 'a>, value: ExprId, letter: char, out: &mut Block<'a>) -> ExprId {
    if let Expr::Name(_) = emitter.ast.expr(value) {
        return value;
    }
    let name = emitter.temp(letter);
    out.push(local(name, value));
    emitter.ast.name(name)
}

/// Hoists a compound entry out of an unallocated struct literal and replaces it in place so it
/// is evaluated once before its check runs.
fn hoist_entry<'a>(emitter: &Emitter<'_, 'a>, ty: TypeId, entry_expr: ExprId, out: &mut Block<'a>) -> ExprId {
    let ast = emitter.ast;
    if let Expr::Name(_) = ast.expr(entry_expr) {
        return entry_expr;
    }
    let name = emitter.temp('F');
    let definition = ast.push(ast.expr(entry_expr));
    let decl = match check_local_type(emitter, ty) {
        Some(ty_name) => typed_local(name, ty_name, definition),
        None => local(name, definition),
    };
    out.push(decl);
    ast.replace(entry_expr, Expr::Name(name));
    ast.name(name)
}

fn below(ast: &Ast<'_>, value: ExprId, limit: ExprId) -> ExprId {
    ast.lt(ast.invoke(ABS, [value]), limit)
}

fn non_finite_sum(ast: &Ast<'_>, sum: ExprId) -> ExprId {
    ast.ne(ast.mul(sum, ast.number(0)), ast.number(0))
}
