//! Field checks (`@utf8`, `@finite`): the Luau that tests the values of checked fields, walking
//! each value by its schema type as a handler sees it. A writer runs the tests on its arguments
//! before it writes anything, and raises an error on the first that fails; a reader runs them on
//! a message it has read, before it keeps a delta's values or delivers, and refuses the frame.
//! The bytes sent are the same with or without a check, so a field with none costs nothing.
//!
//! A value is finite when its magnitude is below the first one its type cannot hold: `math.huge`
//! for an f64, and `F32_LIMIT` for an f32 and a vector's axes, since a larger f64 is written as
//! an f32 infinity, which the reader would refuse.

use super::read::Reader;
use crate::codegen::emitter::Emitter;
use crate::luau::builtins::{ABS, UTF8_LEN};
use crate::luau::{Ast, BinOp, Block, Branch, Expr, ExprId, Stmt, local, when};
use crate::schema::{Field, FieldChecks, ListForm, StructId, Type, TypeId, UNION_TAG};

/// The smallest magnitude an f32 rounds to infinity: halfway between the largest f32 and 2^128.
const F32_LIMIT: f64 = 340_282_356_779_733_661_637_539_395_458_142_568_448.0;

/// Which check a value failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    NotUtf8,
    /// NaN, infinite, or past what its f32 holds.
    NotFinite,
}

impl Failure {
    /// The writer's error for the value at `place`, such as `Chat.Lines[]`.
    pub(super) fn message(self, place: &str) -> String {
        match self {
            Failure::NotUtf8 => format!("Courier: {place} must be UTF-8"),
            Failure::NotFinite => format!("Courier: {place} must be a finite number, not NaN or infinity"),
        }
    }
}

/// The tests over `values`, one for each of `fields`, of the fields that are checked. A value
/// that is not already a local or parameter is bound to one first, so a struct the reader
/// builds in place is built once, and `values` hands that local back. `on_failure` makes what runs when a test fails, from
/// the failed value's place, which starts with `owner`.
pub(super) fn check_fields<'a>(
    emitter: &Emitter<'_, 'a>,
    owner: &str,
    fields: &'a [Field<'a>],
    values: &mut [ExprId],
    on_failure: &dyn Fn(Failure, &str) -> Block<'a>,
) -> Block<'a> {
    assert_eq!(fields.len(), values.len(), "a value for each field");
    let walk = Walk { emitter, on_failure };
    let mut out = Vec::new();
    for (field, value) in fields.iter().zip(values.iter_mut()) {
        if !emitter.schema.is_checked(field) {
            continue;
        }
        *value = named(emitter, *value, 'C', &mut out);
        walk.value(field.ty, field.checks, *value, &format!("{owner}.{}", field.name), &mut out);
    }
    out
}

struct Walk<'w, 'e, 'a> {
    emitter: &'w Emitter<'e, 'a>,
    on_failure: &'w dyn Fn(Failure, &str) -> Block<'a>,
}

impl<'a> Walk<'_, '_, 'a> {
    /// Whether a value of `ty`, under the field's `checks`, has anything to test.
    fn has_tests(&self, ty: TypeId, checks: FieldChecks) -> bool {
        !checks.is_none() || self.emitter.schema.holds_checks(ty)
    }

    /// Tests `value`, a value of `ty`: the field's own `checks` reach through its optional and
    /// lists, and each struct or variant field inside brings its own.
    fn value(&self, ty: TypeId, checks: FieldChecks, value: ExprId, place: &str, out: &mut Block<'a>) {
        let (schema, ast) = (self.emitter.schema, self.emitter.ast);
        match *schema.ty(ty) {
            Type::Optional(inner) => {
                let mut tests = Vec::new();
                self.value(inner, checks, value, place, &mut tests);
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
                self.value(entry, FieldChecks::default(), ast.name(item), &format!("{place}[]"), &mut tests);
                let key = self.emitter.temp('K');
                out.push(Stmt::ForIn { names: vec![key, item], values: vec![value], body: tests });
            }
            Type::Struct(id) => self.fields(&schema.structure(id).fields, value, place, out),
            Type::Union(id) => {
                let mut branches = Vec::new();
                for variant in &schema.union(id).variants {
                    if variant.fields.iter().any(|field| schema.is_checked(field)) {
                        let mut tests = Vec::new();
                        self.fields(&variant.fields, value, place, &mut tests);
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
            Type::Real { wide } if checks.finite => {
                let limit = if wide { ast.fixed("math.huge") } else { ast.number(F32_LIMIT) };
                let finite = below(ast, value, limit);
                out.push(when(ast.not(finite), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::RealVector if checks.finite => {
                let limit = ast.number(F32_LIMIT);
                let x = below(ast, ast.field(value, "X"), limit);
                let y = below(ast, ast.field(value, "Y"), limit);
                let z = below(ast, ast.field(value, "Z"), limit);
                let finite = ast.binary(BinOp::And, ast.binary(BinOp::And, x, y), z);
                out.push(when(ast.not(finite), (self.on_failure)(Failure::NotFinite, place)));
            }
            Type::RealVec2 if checks.finite => {
                let limit = ast.number(F32_LIMIT);
                let x = below(ast, ast.field(value, "X"), limit);
                let y = below(ast, ast.field(value, "Y"), limit);
                let finite = ast.binary(BinOp::And, x, y);
                out.push(when(ast.not(finite), (self.on_failure)(Failure::NotFinite, place)));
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

    /// Tests each item of `list`, whose items are of type `element`.
    fn items(&self, element: TypeId, checks: FieldChecks, list: ExprId, place: &str, out: &mut Block<'a>) {
        if !self.has_tests(element, checks) {
            return;
        }
        let ast = self.emitter.ast;
        let mut block = Vec::new();
        let list = named(self.emitter, list, 'L', &mut block);
        let (position, item) = (self.emitter.temp('I'), self.emitter.temp('V'));
        let mut tests = vec![local(item, ast.index(list, ast.name(position)))];
        self.value(element, checks, ast.name(item), place, &mut tests);
        block.push(Stmt::For { variable: position, from: ast.number(1), to: ast.length(list), body: tests });
        out.push(if block.len() == 1 { block.remove(0) } else { Stmt::Do(block) });
    }

    /// Tests the checked fields of a `@soa` (and `@soa @deep`) struct's columns.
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

    /// Tests the checked ones of `fields`, the fields of the struct or variant `value`.
    fn fields(&self, fields: &'a [Field<'a>], value: ExprId, place: &str, out: &mut Block<'a>) {
        let ast = self.emitter.ast;
        for field in fields {
            if self.emitter.schema.is_checked(field) {
                let field_value = named(self.emitter, ast.field(value, &field.name), 'F', out);
                self.value(field.ty, field.checks, field_value, &format!("{place}.{}", field.name), out);
            }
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
        check_fields(self.emitter, "", fields, values, &|_, _| refuse())
    }
}

/// `value` as a name: itself when it is one, or else a new local, named from `letter`, that
/// `out` binds it to.
fn named<'a>(emitter: &Emitter<'_, 'a>, value: ExprId, letter: char, out: &mut Block<'a>) -> ExprId {
    if let Expr::Name(_) = emitter.ast.expr(value) {
        return value;
    }
    let name = emitter.temp(letter);
    out.push(local(name, value));
    emitter.ast.name(name)
}

/// `math.abs(value) < limit`: false for NaN, infinity and anything past `limit`.
fn below(ast: &Ast<'_>, value: ExprId, limit: ExprId) -> ExprId {
    ast.lt(ast.invoke(ABS, [value]), limit)
}
