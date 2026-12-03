//! The module's declarations: the schema's types, the tables of enum and union names, and
//! the handler tables.

use super::emitter::Emitter;
use super::luau_types::{Perspective, enum_index_table, enum_names, handler_type, luau_type, union_index_table};
use super::message::{handlers_table, is_matched_in_turn};
use super::module::Mode;
use crate::luau::{Entry, Name, Stmt, TableStyle, TypeBody};
use crate::schema::{Enum, Event, Schema, Side, Struct, UNION_TAG, Union};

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
    for from in Side::BOTH {
        out.extend(handler_declarations(emitter, from, mode));
    }
    out
}

/// An enum's type, the array of its names that readers index, and, if it has too many names
/// to match in turn, the table that writers look its names up in.
fn enum_declarations<'a>(emitter: &Emitter<'_, 'a>, declared: &'a Enum<'a>) -> Vec<Stmt<'a>> {
    let ast = emitter.ast;
    let names = declared.values.iter().map(|value| Entry { key: None, value: ast.string(value.as_ref()) });
    let table = ast.table(names, TableStyle::EntryPerLine);
    let array_type = format!("{{ {} }}", declared.name);
    let mut out =
        vec![enum_alias(declared), Stmt::Local(enum_names(ast, declared), Some(array_type.into()), Some(table))];
    let values = declared.values.iter().map(|value| value.as_ref());
    if !is_matched_in_turn(declared.values.len()) {
        out.push(index_table(emitter, enum_index_table(ast, declared), values));
    }
    out.push(Stmt::Blank);
    out
}

/// A union's type and, if it has too many variants to match in turn, the table that writers
/// look its variant names up in.
fn union_declarations<'a>(emitter: &Emitter<'_, 'a>, declared: &'a Union<'a>) -> Vec<Stmt<'a>> {
    let mut out = vec![union_alias(emitter.schema, declared)];
    if !is_matched_in_turn(declared.variants.len()) {
        let names = declared.variants.iter().map(|variant| variant.name.as_ref());
        out.push(index_table(emitter, union_index_table(emitter.ast, declared), names));
    }
    out.push(Stmt::Blank);
    out
}

/// `local NAME: { [string]: number } = { First = 0, Second = 1, ... }`.
fn index_table<'a>(emitter: &Emitter<'_, 'a>, name: Name<'a>, names: impl Iterator<Item = &'a str>) -> Stmt<'a> {
    let ast = emitter.ast;
    let entries =
        names.enumerate().map(|(position, name)| Entry { key: Some(name.into()), value: ast.number(position as f64) });
    let table = ast.table(entries, TableStyle::EntryPerLine);
    Stmt::Local(name, Some("{ [string]: number }".into()), Some(table))
}

/// The type of the handlers of the events `from` sends, which the other side receives, and
/// their table.
fn handler_declarations<'a>(emitter: &Emitter<'_, 'a>, from: Side, mode: Mode) -> Vec<Stmt<'a>> {
    let schema = emitter.schema;
    let type_name = match from {
        Side::Client => "ServerHandlers",
        Side::Server => "ClientHandlers",
    };
    let sent: Vec<&Event> = schema.events.iter().filter(|declared| declared.from == from).collect();
    let handlers = sent
        .iter()
        .filter_map(|declared| {
            let handler = handler_type(schema, declared, mode)?;
            Some((declared.name.as_ref().into(), format!("({handler})?").into()))
        })
        .collect();
    let mut out = vec![alias(type_name, "", TypeBody::Fields(handlers))];
    if mode == Mode::Codec || !sent.is_empty() {
        let table = emitter.ast.table([], TableStyle::OneLine);
        out.push(Stmt::Local(Name::Fixed(handlers_table(from)), Some(type_name.into()), Some(table)));
    }
    out.push(Stmt::Blank);
    out
}
