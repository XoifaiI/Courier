//! The type and table declarations of a generated module: aliases for the schema's types, the
//! handler tables, and the tables of enum and union names. A name table is declared only if the
//! generated code uses it, so `lookup_tables` runs after the code is made; this module makes the
//! names of the tables for that code. Readers use an enum's array of names, and writers use the
//! index tables.

use super::emitter::Emitter;
use super::luau_types::{Perspective, handler_type, luau_type, union_body};
use super::options::{Mode, Target};
use crate::luau::{Ast, Entry, Name, Stmt, TableStyle, TypeBody, TypeField, typed_local};
use crate::schema::{Declaration, Enum, Event, Schema, Side, Struct, Union};

/// Enums and unions with at most this many names are matched by comparing names in turn;
/// larger ones look the name up in an index table, which only they declare.
const MAX_CHAIN: usize = 8;

/// Whether `count` names are matched by comparing them in turn, rather than looked up in an
/// index table.
pub(crate) fn compares_names_in_turn(count: usize) -> bool {
    count <= MAX_CHAIN
}

/// What the handlers of the events one side sends are called: their Luau type and the table
/// that holds them. The other side receives those events, so the events a client sends are
/// handled in `ServerHandlers`.
pub(crate) struct HandlerNames {
    pub type_name: &'static str,
    pub table: &'static str,
}

/// The names of the handlers of the events `from` sends.
pub(crate) fn handler_names(from: Side) -> HandlerNames {
    match from {
        Side::Client => HandlerNames { type_name: "ServerHandlers", table: "SERVER_HANDLERS" },
        Side::Server => HandlerNames { type_name: "ClientHandlers", table: "CLIENT_HANDLERS" },
    }
}

/// The symbol kind (`ast.symbol`) of an enum's array of names.
const ENUM_NAMES: &str = "enum names";
/// The symbol kind (`ast.symbol`) of the table from a large enum's or union's names to their
/// indexes.
const INDEX_TABLE: &str = "index table";

fn enum_names_text(declared: &Enum) -> String {
    format!("{}_NAMES", declared.name)
}

fn index_table_text(name: &str) -> String {
    format!("{name}_INDEX")
}

/// The array of an enum's names, in order: `Weapon_NAMES`. Printed apart from any other name
/// spelled alike (`luau::OwnNames`).
pub(crate) fn enum_names<'a>(ast: &Ast<'a>, declared: &Enum) -> Name<'a> {
    ast.symbol(ENUM_NAMES, enum_names_text(declared))
}

/// The table from a large enum's or union's names to their indexes from 0: `Weapon_INDEX`.
/// Enums and unions share one namespace, so their tables share one form.
pub(crate) fn index_table_name<'a>(ast: &Ast<'a>, name: &str) -> Name<'a> {
    ast.symbol(INDEX_TABLE, index_table_text(name))
}

/// `export type name<generics> = body`.
pub(crate) fn alias<'a>(name: &'a str, generics: &'static str, body: TypeBody<'a>) -> Stmt<'a> {
    Stmt::TypeAlias { name: name.into(), generics, body }
}

/// `export type Team = "Red" | "Blue"`: an enum as its names.
fn enum_alias<'a>(declared: &'a Enum) -> Stmt<'a> {
    let union: Vec<String> = declared.values.iter().map(|value| format!("\"{value}\"")).collect();
    alias(&declared.name, "", TypeBody::Inline(union.join(" | ").into()))
}

/// `export type Point = { X: number, Y: number }`: a struct as its receiver sees it.
fn struct_alias<'a>(schema: &Schema, declared: &'a Struct) -> Stmt<'a> {
    let fields = declared.fields.iter().map(|field| TypeField {
        name: field.name.as_ref().into(),
        ty: luau_type(schema, field.ty, Perspective::Receiver).into(),
    });
    alias(&declared.name, "", TypeBody::Fields(fields.collect()))
}

/// `export type Shape = { Kind: "Circle", ... } | ...`: a union as its receiver sees it.
fn union_alias<'a>(schema: &Schema, declared: &'a Union) -> Stmt<'a> {
    alias(&declared.name, "", TypeBody::Inline(union_body(schema, declared, Perspective::Receiver).into()))
}

/// The unions a module declares a type for. Only a serializer's caller sees a function's
/// `{name}Result` union, which it writes and reads as the reply's field; an API module takes and
/// gives a function's results as values, so in `Mode::Api` only the unions the schema declared
/// are typed.
fn typed_unions<'a>(schema: &'a Schema<'a>, mode: Mode) -> Vec<&'a Union<'a>> {
    match mode {
        Mode::Serializer => schema.unions.iter().collect(),
        Mode::Api => declared_unions(schema),
    }
}

/// The unions the schema declared, without the `{name}Result` union of each function.
fn declared_unions<'a>(schema: &'a Schema<'a>) -> Vec<&'a Union<'a>> {
    schema
        .declarations
        .iter()
        .filter_map(|declaration| match *declaration {
            Declaration::Union(id) => Some(schema.union(id)),
            Declaration::Enum(_) | Declaration::Struct(_) => None,
        })
        .collect()
}

/// The type of every enum, struct and union, for `Types.luau`.
pub(crate) fn schema_types<'a>(schema: &'a Schema<'a>) -> Vec<Stmt<'a>> {
    let mut out: Vec<Stmt> = schema.enums.iter().map(enum_alias).collect();
    out.extend(schema.structs.iter().map(|declared| struct_alias(schema, declared)));
    out.extend(declared_unions(schema).into_iter().map(|declared| union_alias(schema, declared)));
    out.push(Stmt::Blank);
    out
}

/// `local TABLE: { [string]: number } = { First = 0, Second = 1, ... }`, from each of `keys`
/// to its position.
fn index_table<'a>(ast: &Ast<'a>, table: Name<'a>, keys: impl Iterator<Item = &'a str>) -> Stmt<'a> {
    let entries =
        keys.enumerate().map(|(position, key)| Entry { key: Some(key.into()), value: ast.number(position as f64) });
    let value = ast.table(entries, TableStyle::EntryPerLine);
    typed_local(table, "{ [string]: number }", value)
}

/// The tables of enum and union names the module's code used, once all of it is made: an
/// enum's array of names that readers index, and the table that writers look a large enum's
/// or union's names up in.
pub(crate) fn lookup_tables<'a>(emitter: &Emitter<'_, 'a>) -> Vec<Stmt<'a>> {
    let (schema, ast) = (emitter.schema, emitter.ast);
    let mut out = Vec::new();
    for declared in &schema.enums {
        if ast.has_symbol(ENUM_NAMES, enum_names_text(declared)) {
            let names = declared.values.iter().map(|value| Entry { key: None, value: ast.string(value.as_ref()) });
            let table = ast.table(names, TableStyle::EntryPerLine);
            let array_type = format!("{{ {} }}", declared.name);
            out.push(typed_local(enum_names(ast, declared), array_type, table));
        }
        if ast.has_symbol(INDEX_TABLE, index_table_text(&declared.name)) {
            let values = declared.values.iter().map(|value| value.as_ref());
            out.push(index_table(ast, index_table_name(ast, &declared.name), values));
        }
    }
    for declared in &schema.unions {
        if ast.has_symbol(INDEX_TABLE, index_table_text(&declared.name)) {
            let names = declared.variants.iter().map(|variant| variant.name.as_ref());
            out.push(index_table(ast, index_table_name(ast, &declared.name), names));
        }
    }
    if !out.is_empty() {
        out.push(Stmt::Blank);
    }
    out
}

/// The type of the handlers of the events `from` sends, which the other side receives, and
/// their table.
fn handler_declarations<'a>(emitter: &Emitter<'_, 'a>, from: Side, mode: Mode) -> Vec<Stmt<'a>> {
    let schema = emitter.schema;
    let names = handler_names(from);
    let sent: Vec<&Event> = schema.events.iter().filter(|declared| declared.from == from).collect();
    let handlers = sent
        .iter()
        .filter_map(|declared| {
            let handler = handler_type(schema, declared, mode)?;
            Some(TypeField { name: declared.name.as_ref().into(), ty: format!("({handler})?").into() })
        })
        .collect();
    let mut out = vec![alias(names.type_name, "", TypeBody::Fields(handlers))];
    // A serializer returns both tables to its user (`module::serializer_exports`), so it declares
    // them even when empty. An API module reads a side's table only for the events that side sends.
    if mode == Mode::Serializer || !sent.is_empty() {
        let table = emitter.ast.table([], TableStyle::OneLine);
        out.push(typed_local(Name::Fixed(names.table), names.type_name, table));
    }
    out.push(Stmt::Blank);
    out
}

/// The types and tables the writers and readers use. An API module holds only the handlers of
/// what the other side sends; a serializer holds both sides'.
pub(crate) fn declarations<'a>(emitter: &Emitter<'_, 'a>, target: Target) -> Vec<Stmt<'a>> {
    let schema = emitter.schema;
    let mut out = vec![alias("Stream", "", TypeBody::Inline("buffer".into())), Stmt::Blank];
    for declared in &schema.enums {
        out.extend([enum_alias(declared), Stmt::Blank]);
    }
    for declared in &schema.structs {
        out.extend([struct_alias(schema, declared), Stmt::Blank]);
    }
    for declared in typed_unions(schema, target.mode()) {
        out.extend([union_alias(schema, declared), Stmt::Blank]);
    }
    for from in Side::BOTH.into_iter().filter(|&from| target.reads(from)) {
        out.extend(handler_declarations(emitter, from, target.mode()));
    }
    out
}
