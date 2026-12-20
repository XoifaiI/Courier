//! The Luau types, as strings, of schema types, handlers and middleware calls. `declarations`
//! emits the declarations that use them.

use super::options::Mode;
use crate::luau::{Name, TypedName};
use crate::schema::{Event, Field, ListForm, Role, Schema, Side, StructId, Type, TypeId, UNION_TAG, Union};

/// The fields of a view (`@view`) that its receiver gets, and the name of `Read`'s parameter. A
/// view's type is built here (`luau_type`) and its value in `message/view.rs`.
pub(crate) const VIEW_COUNT: &str = "Count";
pub(crate) const VIEW_READ: &str = "Read";
pub(crate) const VIEW_INDEX: &str = "Index";

/// Whose view of a value a Luau type describes. The schema's structs and unions are declared as
/// the receiver sees them, so a sender's view of one that holds an instance or a view is spelled
/// out where it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Perspective {
    /// What a sender passes.
    Sender,
    /// What a receiver gets: nil for an instance that did not arrive.
    Receiver,
}

/// The Luau class of an instance: its schema's class, or any instance.
pub(crate) fn instance_class(class: Option<&str>) -> &str {
    class.unwrap_or("Instance")
}

/// The type of an item of a list or a value of a map. A list or map skips instances that did
/// not arrive, so its instances are never nil.
fn non_nil_type(schema: &Schema, ty: TypeId, perspective: Perspective) -> String {
    match schema.ty(ty) {
        Type::Instance { class } => instance_class(class.as_deref()).to_string(),
        _ => luau_type(schema, ty, perspective),
    }
}

/// `Name: Type` for each of `fields`, as `perspective` sees them.
fn entries(schema: &Schema, fields: &[Field], perspective: Perspective) -> Vec<String> {
    fields.iter().map(|field| format!("{}: {}", field.name, luau_type(schema, field.ty, perspective))).collect()
}

/// A union's table types, as `perspective` sees them. A union whose variants all lack fields is
/// one table type, with the tag one of the names; otherwise there is one per variant.
pub(crate) fn union_body(schema: &Schema, declared: &Union, perspective: Perspective) -> String {
    if declared.variants.iter().all(|variant| variant.fields.is_empty()) {
        let names: Vec<String> = declared.variants.iter().map(|variant| format!("\"{}\"", variant.name)).collect();
        return format!("{{ {UNION_TAG}: {} }}", names.join(" | "));
    }
    let variants: Vec<String> = declared
        .variants
        .iter()
        .map(|variant| {
            let mut fields = vec![format!("{UNION_TAG}: \"{}\"", variant.name)];
            fields.extend(entries(schema, &variant.fields, perspective));
            format!("{{ {} }}", fields.join(", "))
        })
        .collect();
    variants.join(" | ")
}

/// The Luau type of a `@soa` struct of lists (recursing into nested structs when `deep`).
fn columns_type(schema: &Schema, id: StructId, deep: bool, perspective: Perspective) -> String {
    let columns: Vec<String> = schema
        .structure(id)
        .fields
        .iter()
        .map(|field| match schema.ty(field.ty) {
            Type::Struct(nested) if deep => {
                format!("{}: {}", field.name, columns_type(schema, *nested, true, perspective))
            }
            _ => format!("{}: {{ {} }}", field.name, luau_type(schema, field.ty, perspective)),
        })
        .collect();
    format!("{{ {} }}", columns.join(", "))
}

/// The Luau type of a schema type, as `perspective` sees it.
pub(crate) fn luau_type(schema: &Schema, ty: TypeId, perspective: Perspective) -> String {
    match schema.ty(ty) {
        Type::Bool => "boolean".to_string(),
        Type::Int { .. } | Type::Float { .. } | Type::Real { .. } => "number".to_string(),
        Type::Vector { .. } | Type::Vec2 { .. } | Type::RealVector | Type::RealVec2 | Type::Unit { .. } => {
            "Vector3".to_string()
        }
        Type::Rotation { .. } | Type::CFrame { .. } => "CFrame".to_string(),
        Type::Enum(id) => schema.enumeration(*id).name.to_string(),
        Type::Struct(id) => {
            let declared = schema.structure(*id);
            let seen = entries(schema, &declared.fields, perspective);
            if perspective == Perspective::Sender && seen != entries(schema, &declared.fields, Perspective::Receiver) {
                format!("{{ {} }}", seen.join(", "))
            } else {
                declared.name.to_string()
            }
        }
        Type::Union(id) => {
            let declared = schema.union(*id);
            let seen = union_body(schema, declared, perspective);
            if perspective == Perspective::Sender && seen != union_body(schema, declared, Perspective::Receiver) {
                format!("({seen})")
            } else {
                declared.name.to_string()
            }
        }
        Type::Optional(inner) => {
            let inner = luau_type(schema, *inner, perspective);
            // Not marked a second time: a receiver's instance is already `Class?`.
            if inner.ends_with('?') { inner } else { format!("{inner}?") }
        }
        // A receiver's view: `Read` returns an item's fields, or the item when not a struct.
        Type::Array { element, form: ListForm::View, .. } if perspective == Perspective::Receiver => {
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
            format!("{{ {VIEW_COUNT}: number, {VIEW_READ}: ({VIEW_INDEX}: number) -> {item} }}")
        }
        // A struct of lists, each of a field's values (and nested structs of lists with `@deep`).
        Type::Array { element, form: ListForm::Columns { deep, .. }, .. } => {
            let Type::Struct(id) = schema.ty(*element) else { panic!("a list held as columns holds structs") };
            columns_type(schema, *id, *deep, perspective)
        }
        Type::Array { element, .. } => format!("{{ {} }}", non_nil_type(schema, *element, perspective)),
        Type::Map { key, value, .. } => {
            format!("{{ [{}]: {} }}", luau_type(schema, *key, perspective), non_nil_type(schema, *value, perspective))
        }
        Type::Ascii(_) | Type::String(_) => "string".to_string(),
        Type::Buffer(_) => "buffer".to_string(),
        Type::Instance { class } => {
            let class = instance_class(class.as_deref());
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
pub(crate) struct Typed<'a> {
    pub name: &'a str,
    pub local: Name<'a>,
    pub ty: String,
}

impl<'a> Typed<'a> {
    /// A parameter held in a local of its own name.
    pub(crate) fn new(name: &'a str, ty: impl Into<String>) -> Typed<'a> {
        Typed { name, local: Name::Fixed(name), ty: ty.into() }
    }

    /// A message's field, held in its field local.
    pub(crate) fn field(name: &'a str, ty: impl Into<String>) -> Typed<'a> {
        Typed { name, local: Name::Field(name), ty: ty.into() }
    }

    /// The function parameter that holds it.
    pub(crate) fn parameter(&self) -> TypedName<'a> {
        TypedName::new(self.local, self.ty.clone())
    }
}

/// Each field with its Luau type, as `perspective` sees it.
pub(crate) fn typed_fields<'a>(schema: &Schema, fields: &'a [Field], perspective: Perspective) -> Vec<Typed<'a>> {
    fields.iter().map(|field| Typed::field(&field.name, luau_type(schema, field.ty, perspective))).collect()
}

/// The column parameters for a `@batch` event: `Count: number`, followed by `{ T }` for each field.
pub(crate) fn batch_parameters<'a>(schema: &Schema, fields: &'a [Field]) -> Vec<Typed<'a>> {
    let mut all = Vec::with_capacity(fields.len() + 1);
    all.push(Typed::new("Count", "number"));
    for field in fields {
        let ty = format!("{{ {} }}", luau_type(schema, field.ty, Perspective::Sender));
        all.push(Typed::field(&field.name, ty));
    }
    all
}

/// The function parameters that hold `typed`.
pub(crate) fn parameters<'a>(typed: &[Typed<'a>]) -> Vec<TypedName<'a>> {
    typed.iter().map(Typed::parameter).collect()
}

/// `(Name: Type, ...) -> results`. A parameter whose name a later one has too, such as the
/// `Sender` before a field named `Sender`, is left unlabelled, so the field keeps its name.
pub(crate) fn function_type(typed: &[Typed], results: &str) -> String {
    let labelled: Vec<String> = typed
        .iter()
        .enumerate()
        .map(|(index, each)| {
            if typed[index + 1..].iter().any(|later| later.name == each.name) {
                each.ty.clone()
            } else {
                format!("{}: {}", each.name, each.ty)
            }
        })
        .collect();
    format!("({}) -> {results}", labelled.join(", "))
}

/// The types of `fields` as a function returns them: `(Type, ...)`.
pub(crate) fn returns(schema: &Schema, fields: &[Field], perspective: Perspective) -> String {
    let types: Vec<String> = fields.iter().map(|field| luau_type(schema, field.ty, perspective)).collect();
    format!("({})", types.join(", "))
}

/// The Luau type of whoever sent a message, as readers and handlers take it: a Player in an API
/// module, which the runtime passes; anything in a serializer, whose caller chooses what stands for
/// a sender. A native function given an argument that does not match its annotation runs
/// interpreted, so a serializer's readers must not narrow it.
pub(crate) fn sender_type(mode: Mode) -> &'static str {
    match mode {
        Mode::Api => "Player",
        Mode::Serializer => "any",
    }
}

/// The fields a caller passes: a request's first field is its call id.
pub(crate) fn arguments<'e, 's>(event: &'e Event<'s>) -> &'e [Field<'s>] {
    match event.role {
        Role::Request(_) => &event.fields[1..],
        Role::Message | Role::Reply(_) => &event.fields,
    }
}

/// The type of an event's handler. `None` only for a reply in an API module: a serializer has a
/// handler for every event, replies included.
pub(crate) fn handler_type(schema: &Schema, event: &Event, mode: Mode) -> Option<String> {
    let mut handler_parameters = Vec::new();
    if event.from == Side::Client {
        handler_parameters.push(Typed::new("Sender", sender_type(mode)));
    }
    match (mode, event.role) {
        (Mode::Serializer, _) | (Mode::Api, Role::Message) => {
            handler_parameters.extend(typed_fields(schema, &event.fields, Perspective::Receiver));
            Some(function_type(&handler_parameters, "()"))
        }
        (Mode::Api, Role::Request(function)) => {
            handler_parameters.extend(typed_fields(schema, arguments(event), Perspective::Receiver));
            let results = returns(schema, &schema.function(function).results, Perspective::Sender);
            Some(function_type(&handler_parameters, &results))
        }
        (Mode::Api, Role::Reply(_)) => None,
    }
}

/// The type of a middleware's view of one call of an event.
pub(crate) fn call_type(schema: &Schema, event: &Event) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sender_passes_every_instance_its_structs_and_unions_hold() {
        let schema = crate::schema::parse(
            "struct Holder { Part: Instance(BasePart), Label: u8 }
struct Plain { Label: u8 }
struct Outer { Inner: Holder, Parts: Instance(BasePart)[] }
union Pick { Some { Part: Instance(BasePart) }, None }
event Hit from Client { A: Holder, B: Plain, C: Outer, D: Pick?, E: Holder[] }",
        )
        .expect("the schema parses");
        let fields = &schema.events[0].fields;
        let seen = |perspective| -> Vec<String> {
            fields.iter().map(|field| luau_type(&schema, field.ty, perspective)).collect()
        };
        assert_eq!(seen(Perspective::Receiver), ["Holder", "Plain", "Outer", "Pick?", "{ Holder }"]);
        assert_eq!(
            seen(Perspective::Sender),
            [
                "{ Part: BasePart, Label: number }",
                "Plain",
                "{ Inner: { Part: BasePart, Label: number }, Parts: { BasePart } }",
                "({ Kind: \"Some\", Part: BasePart } | { Kind: \"None\" })?",
                "{ { Part: BasePart, Label: number } }",
            ]
        );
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
        let clashing = [Typed::new("Sender", "Player"), Typed::field("Sender", "number")];
        assert_eq!(
            function_type(&clashing, "()"),
            "(Player, Sender: number) -> ()",
            "a field keeps the label it shares"
        );
    }
}
