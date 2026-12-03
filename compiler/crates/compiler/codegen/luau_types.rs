//! Luau types for schema types and handlers.

use super::module::Mode;
use crate::luau::{Name, Parameter};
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
        Type::Int { .. } | Type::Float { .. } | Type::Real { .. } => "number".to_string(),
        Type::Vector { .. } | Type::RealVector => "Vector3".to_string(),
        Type::Rotation { .. } | Type::CFrame { .. } => "CFrame".to_string(),
        Type::Enum(id) => schema.enumeration(*id).name.to_string(),
        Type::Struct(id) => schema.structure(*id).name.to_string(),
        Type::Union(id) => schema.union(*id).name.to_string(),
        Type::Optional(inner) => {
            let inner = luau_type(schema, *inner, perspective);
            if inner.ends_with('?') { inner } else { format!("{inner}?") }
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

/// A name with its Luau type: a parameter or a field.
#[derive(Debug, Clone)]
pub struct Typed<'a> {
    pub name: &'a str,
    pub ty: String,
}

impl<'a> Typed<'a> {
    pub fn new(name: &'a str, ty: impl Into<String>) -> Typed<'a> {
        Typed { name, ty: ty.into() }
    }

    pub fn parameter(&self) -> Parameter<'a> {
        Parameter::new(Name::Fixed(self.name), self.ty.clone())
    }
}

pub fn fields_typed<'a>(schema: &Schema, fields: &'a [Field], perspective: Perspective) -> Vec<Typed<'a>> {
    fields.iter().map(|field| Typed::new(&field.name, luau_type(schema, field.ty, perspective))).collect()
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

/// `WeaponKind` as `WEAPON_KIND`, for the names of generated tables.
pub fn screaming(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    for (position, character) in text.chars().enumerate() {
        if character.is_ascii_uppercase() && position > 0 {
            out.push('_');
        }
        out.push(character.to_ascii_uppercase());
    }
    out
}

/// The table of an enum: its names in order, and each name's index from 0.
pub fn enum_table(declared: &Enum) -> String {
    format!("{}_ENUM", screaming(&declared.name))
}

/// The table from a large union's variant names to their indexes.
pub fn union_index_table(declared: &Union) -> String {
    format!("{}_INDEX", screaming(&declared.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screaming_splits_words() {
        assert_eq!(screaming("WeaponKind"), "WEAPON_KIND");
        assert_eq!(screaming("Hit"), "HIT");
    }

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
