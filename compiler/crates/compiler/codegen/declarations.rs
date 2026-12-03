//! The module's declarations: the schema's types, the tables of enum and union names, and
//! the handler tables.

use super::emitter::Emitter;
use super::luau_types::{Perspective, enum_table, handler_type, luau_type, union_index_table};
use super::message::{MAX_CHAIN, handlers_table};
use super::module::Mode;
use crate::layout::Direction;
use crate::luau::{Entry, Name, Stmt, TableStyle, TypeBody};
use crate::schema::{Enum, Schema, Side, Struct, UNION_TAG, Union};

/// `type name<generics> = body`.
pub fn alias<'a>(name: &'a str, generics: &'static str, body: TypeBody<'a>) -> Stmt<'a> {
    Stmt::TypeAlias { name: name.into(), generics, body }
}

fn enum_alias<'a>(declared: &'a Enum) -> Stmt<'a> {
    let union: Vec<String> = declared.values.iter().map(|value| format!("\"{value}\"")).collect();
    alias(&declared.name, "", TypeBody::Inline(union.join(" | ").into()))
}

fn struct_alias<'a>(schema: &Schema, declared: &'a Struct) -> Stmt<'a> {
    let fields = declared
        .fields
        .iter()
        .map(|field| (field.name.as_ref().into(), luau_type(schema, field.ty, Perspective::Receiver).into()));
    alias(&declared.name, "", TypeBody::Fields(fields.collect()))
}

fn union_alias<'a>(schema: &Schema, declared: &'a Union) -> Stmt<'a> {
    if declared.variants.iter().all(|variant| variant.fields.is_empty()) {
        let names: Vec<String> = declared.variants.iter().map(|variant| format!("\"{}\"", variant.name)).collect();
        return alias(&declared.name, "", TypeBody::Inline(format!("{{ {UNION_TAG}: {} }}", names.join(" | ")).into()));
    }
    let variants: Vec<String> = declared
        .variants
        .iter()
        .map(|variant| {
            let mut fields = vec![format!("{UNION_TAG}: \"{}\"", variant.name)];
            let typed = variant
                .fields
                .iter()
                .map(|field| format!("{}: {}", field.name, luau_type(schema, field.ty, Perspective::Receiver)));
            fields.extend(typed);
            format!("{{ {} }}", fields.join(", "))
        })
        .collect();
    alias(&declared.name, "", TypeBody::Inline(variants.join(" | ").into()))
}

/// The type of every enum, struct and union, for `init.luau`.
pub fn schema_types<'a>(schema: &'a Schema<'a>) -> Vec<Stmt<'a>> {
    let mut out: Vec<Stmt> = schema.enums.iter().map(enum_alias).collect();
    out.extend(schema.structs.iter().map(|declared| struct_alias(schema, declared)));
    out.extend(schema.unions.iter().map(|declared| union_alias(schema, declared)));
    out.push(Stmt::Blank);
    out
}

/// The types and tables the writers and readers use.
pub fn declarations<'a>(emitter: &Emitter<'_, 'a>, mode: Mode) -> Vec<Stmt<'a>> {
    let schema = emitter.schema;
    let mut out = vec![alias("Stream", "", TypeBody::Inline("buffer".into())), Stmt::Blank];
    for declared in &schema.enums {
        out.extend(enum_declarations(emitter, declared));
    }
    for declared in &schema.structs {
        out.extend([struct_alias(schema, declared), Stmt::Blank]);
    }
    for declared in &schema.unions {
        out.extend(union_declarations(emitter, declared));
    }
    for direction in &emitter.layout.directions {
        out.extend(handler_declarations(emitter, direction, mode));
    }
    out
}

/// An enum's type, and its table from position to name and name to position.
fn enum_declarations<'a>(emitter: &Emitter<'_, 'a>, declared: &'a Enum<'a>) -> Vec<Stmt<'a>> {
    let ast = emitter.ast;
    let mut entries: Vec<Entry> =
        declared.values.iter().map(|value| Entry { key: None, value: ast.string(value.as_ref()) }).collect();
    entries.extend(
        declared
            .values
            .iter()
            .enumerate()
            .map(|(position, value)| Entry { key: Some(value.as_ref().into()), value: ast.number(position as f64) }),
    );
    let name = ast.symbol(enum_table(declared));
    let table = ast.table(entries, TableStyle::EntryPerLine);
    vec![enum_alias(declared), Stmt::Local(name, Some("{ [any]: any }".into()), Some(table)), Stmt::Blank]
}

/// A union's type and, if it has too many variants to match in turn, its table from
/// variant name to position.
fn union_declarations<'a>(emitter: &Emitter<'_, 'a>, declared: &'a Union<'a>) -> Vec<Stmt<'a>> {
    let ast = emitter.ast;
    let mut out = vec![union_alias(emitter.schema, declared)];
    if declared.variants.len() > MAX_CHAIN {
        let indices = declared.variants.iter().enumerate().map(|(position, variant)| Entry {
            key: Some(variant.name.as_ref().into()),
            value: ast.number(position as f64),
        });
        let name = ast.symbol(union_index_table(declared));
        let table = ast.table(indices, TableStyle::EntryPerLine);
        out.push(Stmt::Local(name, Some("{ [string]: number }".into()), Some(table)));
    }
    out.push(Stmt::Blank);
    out
}

/// The type of the handlers of the events one side receives, and their table.
fn handler_declarations<'a>(emitter: &Emitter<'_, 'a>, direction: &Direction, mode: Mode) -> Vec<Stmt<'a>> {
    let schema = emitter.schema;
    let type_name = match direction.from {
        Side::Client => "ServerHandlers",
        Side::Server => "ClientHandlers",
    };
    let handlers = direction
        .events
        .iter()
        .filter_map(|event| {
            let declared = &schema.events[event.event];
            let handler = handler_type(schema, declared, mode)?;
            Some((declared.name.as_ref().into(), format!("({handler})?").into()))
        })
        .collect();
    let mut out = vec![alias(type_name, "", TypeBody::Fields(handlers))];
    if mode == Mode::Codec || !direction.events.is_empty() {
        let table = emitter.ast.table([], TableStyle::OneLine);
        out.push(Stmt::Local(Name::Fixed(handlers_table(direction.from)), Some(type_name.into()), Some(table)));
    }
    out.push(Stmt::Blank);
    out
}
