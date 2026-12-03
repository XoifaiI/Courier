//! Luau types for schema types and handlers.

use super::module::Mode;
use crate::luau::{Ast, Name, Parameter};
use crate::schema::{Enum, Event, Field, Role, Schema, Side, Type, TypeId, Union};

/// Whose view of a value a Luau type describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perspective {
    /// What a sender passes.
    Sender,
    /// What a receiver gets: nil for an instance that did not arrive.
    Receiver,
}

/// The Luau type of a schema type, as `perspective` sees it.
pub fn luau_type(schema: &Schema, ty: TypeId, perspective: Perspective) -> String {
    match schema.ty(ty) {
        Type::Bool => "boolean".to_string(),
        Type::Ascii(_) => "string".to_string(),
        Type::Int { .. } | Type::Float { .. } | Type::Real { .. } => "number".to_string(),
        Type::Vector { .. } | Type::RealVector | Type::Unit { .. } => "Vector3".to_string(),
        Type::Rotation { .. } | Type::CFrame { .. } => "CFrame".to_string(),
        Type::Enum(id) => schema.enumeration(*id).name.to_string(),
        Type::Struct(id) => schema.structure(*id).name.to_string(),
        Type::Union(id) => schema.union(*id).name.to_string(),
        Type::Optional(inner) => {
            let inner = luau_type(schema, *inner, perspective);
            if inner.ends_with('?') { inner } else { format!("{inner}?") }
        }
        // A receiver's view: `Read` returns an item's fields, or the item when not a struct.
        Type::Array { element, form, .. } if form.view && perspective == Perspective::Receiver => {
            let item = match schema.ty(*element) {
                Type::Struct(id) => {
                    let fields: Vec<String> = schema
                        .structure(*id)
                        .fields
                        .iter()
                        .map(|field| luau_type(schema, field.ty, perspective))
                        .collect();
                    format!("({})", fields.join(", "))
                }
                _ => luau_type(schema, *element, perspective),
            };
            format!("{{ Count: number, Read: (Index: number) -> {item} }}")
        }
        // A struct of lists, each of a field's values. Its fields hold no nil.
        Type::Array { element, form, .. } if form.columns => {
            let Type::Struct(id) = schema.ty(*element) else { panic!("a list held as columns holds structs") };
            let columns: Vec<String> = schema
                .structure(*id)
                .fields
                .iter()
                .map(|field| format!("{}: {{ {} }}", field.name, luau_type(schema, field.ty, perspective)))
                .collect();
            format!("{{ {} }}", columns.join(", "))
        }
        // A list or map skips instances that did not arrive, so its instances are never nil.
        Type::Array { element, .. } => {
            if let Type::Instance { class } = schema.ty(*element) {
                format!("{{ {} }}", class.as_deref().unwrap_or("Instance"))
            } else {
                format!("{{ {} }}", luau_type(schema, *element, perspective))
            }
        }
        Type::Map { key, value, .. } => {
            let value = if let Type::Instance { class } = schema.ty(*value) {
                class.as_deref().unwrap_or("Instance").to_string()
            } else {
                luau_type(schema, *value, perspective)
            };
            format!("{{ [{}]: {value} }}", luau_type(schema, *key, perspective))
        }
        Type::Text(_) => "string".to_string(),
        Type::Buffer(_) => "buffer".to_string(),
        Type::Instance { class } => {
            let class = class.as_deref().unwrap_or("Instance");
            match perspective {
                Perspective::Sender => class.to_string(),
                Perspective::Receiver => format!("{class}?"),
            }
        }
        Type::Handle => "InstanceHandle".to_string(),
    }
}

/// A name with its Luau type: a parameter or a field. `name` labels it in a function type;
/// `local` holds it in the function, and differs for a field whose name is taken.
#[derive(Debug, Clone)]
pub struct Typed<'a> {
    pub name: &'a str,
    pub local: Name<'a>,
    pub ty: String,
}

impl<'a> Typed<'a> {
    pub fn new(name: &'a str, ty: impl Into<String>) -> Typed<'a> {
        Typed { name, local: Name::Fixed(name), ty: ty.into() }
    }

    /// A message's field, held in its field local.
    pub fn field(name: &'a str, ty: impl Into<String>) -> Typed<'a> {
        Typed { name, local: Name::Field(name), ty: ty.into() }
    }

    pub fn parameter(&self) -> Parameter<'a> {
        Parameter::new(self.local, self.ty.clone())
    }
}

pub fn fields_typed<'a>(schema: &Schema, fields: &'a [Field], perspective: Perspective) -> Vec<Typed<'a>> {
    fields.iter().map(|field| Typed::field(&field.name, luau_type(schema, field.ty, perspective))).collect()
}

pub fn parameters<'a>(typed: &[Typed<'a>]) -> Vec<Parameter<'a>> {
    typed.iter().map(Typed::parameter).collect()
}

pub fn function_type(arguments: &[Typed], returns: &str) -> String {
    let arguments: Vec<String> = arguments.iter().map(|typed| format!("{}: {}", typed.name, typed.ty)).collect();
    format!("({}) -> {returns}", arguments.join(", "))
}

pub fn returns(schema: &Schema, fields: &[Field], perspective: Perspective) -> String {
    let types: Vec<String> = fields.iter().map(|field| luau_type(schema, field.ty, perspective)).collect();
    format!("({})", types.join(", "))
}

/// The Luau type of the player who sent a message.
pub fn sender_type(mode: Mode) -> &'static str {
    match mode {
        Mode::Codec => "any",
        Mode::Api => "Player",
    }
}

/// The type of an event's handler; None for a reply, which has none.
pub fn handler_type(schema: &Schema, event: &Event, mode: Mode) -> Option<String> {
    let mut arguments = Vec::new();
    if event.from == Side::Client {
        arguments.push(Typed::new("Sender", sender_type(mode)));
    }
    match (mode, event.role) {
        (Mode::Codec, _) | (Mode::Api, Role::Message) => {
            arguments.extend(fields_typed(schema, &event.fields, Perspective::Receiver));
            Some(function_type(&arguments, "()"))
        }
        (Mode::Api, Role::Request(function)) => {
            arguments.extend(fields_typed(schema, &event.fields[1..], Perspective::Receiver));
            Some(function_type(&arguments, &returns(schema, &schema.function(function).results, Perspective::Sender)))
        }
        (Mode::Api, Role::Reply(_)) => None,
    }
}

/// The fields a caller passes: a request's first field is its call id.
pub fn arguments<'e, 's>(event: &'e Event<'s>) -> &'e [Field<'s>] {
    match event.role {
        Role::Request(_) => &event.fields[1..],
        Role::Message | Role::Reply(_) => &event.fields[..],
    }
}

/// The type of a middleware's view of one call of an event.
pub fn call_type(schema: &Schema, event: &Event) -> String {
    let fields: Vec<String> = arguments(event)
        .iter()
        .map(|field| format!("{}: {}", field.name, luau_type(schema, field.ty, Perspective::Receiver)))
        .collect();
    let args = if fields.is_empty() { "{}".to_string() } else { format!("{{ {} }}", fields.join(", ")) };
    let player = if event.from == Side::Client { "Player" } else { "nil" };
    format!(
        "{{ read Name: \"{}\", read Player: {player}, Args: {args}, read Shared: {{ [unknown]: unknown }}, read Reject: (self: unknown, Reason: string) -> () }}",
        event.name
    )
}

/// The array of an enum's names, in order: `Weapon_NAMES`. Printed apart from any other name
/// spelled alike (`luau::OwnNames`).
pub fn enum_names<'a>(ast: &Ast<'a>, declared: &Enum) -> Name<'a> {
    ast.symbol("enum names", format!("{}_NAMES", declared.name))
}

/// The table from a large enum's names to their indexes from 0.
pub fn enum_index_table<'a>(ast: &Ast<'a>, declared: &Enum) -> Name<'a> {
    index_table(ast, &declared.name)
}

/// The table from a large union's variant names to their indexes from 0.
pub fn union_index_table<'a>(ast: &Ast<'a>, declared: &Union) -> Name<'a> {
    index_table(ast, &declared.name)
}

/// Enums and unions share one namespace, so their index tables can share one form.
fn index_table<'a>(ast: &Ast<'a>, name: &str) -> Name<'a> {
    ast.symbol("index table", format!("{name}_INDEX"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_name_their_event_sender_and_arguments() {
        let schema = crate::schema::parse(
            "event Move from Client { X: u8, Part: Instance(BasePart) }
event Ping from Server {}
function Buy from Client { Item: u16 } -> { Ok: bool }",
        )
        .expect("the schema parses");
        let call = call_type(&schema, &schema.events[0]);
        assert!(call.starts_with("{ read Name: \"Move\", read Player: Player, Args: { X: number, Part: BasePart? }"));
        assert!(call_type(&schema, &schema.events[1]).contains("read Player: nil, Args: {},"));
        assert!(call_type(&schema, &schema.events[2]).contains("Args: { Item: number }"));
    }

    #[test]
    fn function_types_name_their_parameters() {
        let arguments = [Typed::new("Sender", "Player"), Typed::new("Hit", "number")];
        assert_eq!(function_type(&arguments, "()"), "(Sender: Player, Hit: number) -> ()");
    }
}
