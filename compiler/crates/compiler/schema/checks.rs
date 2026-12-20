//! The checks that need the whole unit parsed, since a field may name a type declared further
//! on: no type holds itself, no unreliable event carries an Instance, a `@soa` list's struct has
//! no field that may be nil, a `@view` list's items hold no checked field, and a delta event has
//! a field it can leave out.
//!
//! The parser records what each check needs as it reads (`UnitChecks`), and runs them once
//! the unit is read.

use std::collections::HashMap;

use super::types::{Declaration, Schema, StructId, Type, TypeId};
use super::{SchemaError, SchemaFailure, Span};

/// A `@soa` list's struct check, recorded during parsing and verified once cycles are ruled out.
struct ColumnStructCheck {
    id: StructId,
    deep: bool,
    span: Span,
}

/// What the checks after parsing look at, recorded while the unit is read.
#[derive(Default)]
pub(super) struct UnitChecks {
    /// Where each struct and union was declared.
    declaration_spans: HashMap<Declaration, Span>,
    /// Each unreliable event's index in `schema.events`, and where it was declared.
    unreliable_events: Vec<(usize, Span)>,
    /// Each `@soa` list's struct check.
    column_structs: Vec<ColumnStructCheck>,
    /// The item type of each `@view` list, and where the attribute was written.
    view_lists: Vec<(TypeId, Span)>,
    /// Each delta event's index in `schema.events`, and where `@delta` was written.
    delta_events: Vec<(usize, Span)>,
}

impl UnitChecks {
    pub(super) fn declared(&mut self, declaration: Declaration, span: Span) {
        self.declaration_spans.insert(declaration, span);
    }

    pub(super) fn unreliable_event(&mut self, index: usize, span: Span) {
        self.unreliable_events.push((index, span));
    }

    pub(super) fn column_struct(&mut self, id: StructId, deep: bool, span: Span) {
        self.column_structs.push(ColumnStructCheck { id, deep, span });
    }

    pub(super) fn view_list(&mut self, element: TypeId, span: Span) {
        self.view_lists.push((element, span));
    }

    pub(super) fn delta_event(&mut self, index: usize, span: Span) {
        self.delta_events.push((index, span));
    }

    /// Runs every check on the parsed unit.
    ///
    /// # Errors
    ///
    /// The first check that fails, with where its fact was written.
    pub(super) fn run(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        // First, since `holds_instance` would never finish on a type that holds itself.
        self.no_type_holds_itself(schema)?;
        self.unreliable_events_hold_no_instance(schema)?;
        self.column_structs_hold_no_nil(schema)?;
        self.view_items_hold_no_check(schema)?;
        self.delta_events_can_leave_a_field_out(schema)
    }

    fn no_type_holds_itself(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        for &declaration in &schema.declarations {
            let name = match declaration {
                Declaration::Struct(id) => &schema.structure(id).name,
                Declaration::Union(id) => &schema.union(id).name,
                Declaration::Enum(_) => continue,
            };
            let holds_itself = field_types(schema, declaration)
                .into_iter()
                .any(|ty| type_holds(schema, ty, declaration, &mut Vec::new()));
            if holds_itself {
                return Err(SchemaError::HoldsItself(name.to_string()).at(self.declaration_spans[&declaration]));
            }
        }
        Ok(())
    }

    fn unreliable_events_hold_no_instance(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        for &(index, span) in &self.unreliable_events {
            let event = &schema.events[index];
            if event.fields.iter().any(|field| schema.holds_instance(field.ty)) {
                return Err(SchemaError::UnreliableInstances(event.name.to_string()).at(span));
            }
        }
        Ok(())
    }

    /// A list held as a struct of lists finds its length in its first field's list, and each
    /// field's list must be as long, so none may hold a nil. With `@deep`, nested structs are
    /// split into columns too, so their fields may not hold nil either. A struct always has a field.
    fn column_structs_hold_no_nil(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        for check in &self.column_structs {
            if struct_has_nil_field(schema, check.id, check.deep) {
                return Err(SchemaError::ColumnElements.at(check.span));
            }
        }
        Ok(())
    }

    /// A view's item is read when the handler asks for it, after the frame was accepted, so a
    /// check in it could no longer refuse the frame.
    fn view_items_hold_no_check(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        for &(element, span) in &self.view_lists {
            if schema.holds_checks(element) {
                return Err(SchemaError::CheckedView.at(span));
            }
        }
        Ok(())
    }

    fn delta_events_can_leave_a_field_out(&self, schema: &Schema) -> Result<(), SchemaFailure> {
        for &(index, span) in &self.delta_events {
            if !schema.events[index].fields.iter().any(|field| schema.delta_can_skip(field.ty)) {
                return Err(SchemaError::DeltaFields.at(span));
            }
        }
        Ok(())
    }
}

/// Whether any field of struct `id` (and nested structs when `deep`) may hold nil.
fn struct_has_nil_field(schema: &Schema, id: StructId, deep: bool) -> bool {
    schema.structure(id).fields.iter().any(|field| match schema.ty(field.ty) {
        Type::Optional(_) | Type::Instance { .. } => true,
        Type::Struct(nested) if deep => struct_has_nil_field(schema, *nested, true),
        _ => false,
    })
}

/// The types of a declaration's fields, every variant's for a union.
fn field_types(schema: &Schema, declaration: Declaration) -> Vec<TypeId> {
    match declaration {
        Declaration::Struct(id) => schema.structure(id).fields.iter().map(|field| field.ty).collect(),
        Declaration::Union(id) => {
            schema.union(id).variants.iter().flat_map(|variant| &variant.fields).map(|field| field.ty).collect()
        }
        Declaration::Enum(_) => Vec::new(),
    }
}

/// Whether a value of type `ty` can contain a `target`, looking through optionals, arrays, maps
/// and the fields of structs and unions. `seen` lists the declarations already looked into, so a
/// cycle that does not pass through `target` ends.
fn type_holds(schema: &Schema, ty: TypeId, target: Declaration, seen: &mut Vec<Declaration>) -> bool {
    let declaration = match schema.ty(ty) {
        Type::Optional(inner) | Type::Array { element: inner, .. } => return type_holds(schema, *inner, target, seen),
        Type::Map { key, value, .. } => {
            return type_holds(schema, *key, target, seen) || type_holds(schema, *value, target, seen);
        }
        Type::Struct(id) => Declaration::Struct(*id),
        Type::Union(id) => Declaration::Union(*id),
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
        | Type::Handle => return false,
    };
    if declaration == target {
        return true;
    }
    if seen.contains(&declaration) {
        return false;
    }
    seen.push(declaration);
    field_types(schema, declaration).into_iter().any(|inner| type_holds(schema, inner, target, seen))
}
