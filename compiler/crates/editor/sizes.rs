//! How each type and message is sent, in words: the size text hover, inlay hints and completion
//! show. It is worked out by the compiler's layout, so it matches what courier builds.

use courier_compiler::layout::{self, EventLayout, Layout, Measure};
use courier_compiler::schema::{Bounds, EnumId, Field, Role, Schema, Struct, StructId, Type, TypeId, UnionId};

/// Hover lists an enum's values when it has at most this many.
const MAX_LISTED_ENUM_VALUES: usize = 8;

/// What hover and inlay hints say of a type the compiler cannot lay out.
pub(crate) const DOES_NOT_LAY_OUT: &str = "does not lay out";

/// `a` or `an`, whichever goes before `number` read aloud in English: `an` before 8, 80 and the
/// like, and before 11 and 18 and their thousands, millions and so on.
pub fn article(number: u64) -> &'static str {
    let text = number.to_string();
    let leads_with_eleven_or_eighteen = text.len() % 3 == 2 && (text.starts_with("11") || text.starts_with("18"));
    if text.starts_with('8') || leads_with_eleven_or_eighteen { "an" } else { "a" }
}

/// `1 bit` or `N bits`.
pub(crate) fn bits_text(bits: u32) -> String {
    if bits == 1 { "1 bit".to_string() } else { format!("{bits} bits") }
}

/// How many bits something takes: exactly so many, or at least so many when its size varies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    Exactly(u32),
    AtLeast(u32),
}

impl Size {
    /// `bits`, which is the fewest it can take when `varies`, as the compiler's layout measures.
    pub(crate) fn new(bits: u32, varies: bool) -> Size {
        if varies { Size::AtLeast(bits) } else { Size::Exactly(bits) }
    }

    /// `N bits`, or `at least N bits` when the size varies.
    fn text(self) -> String {
        match self {
            Size::Exactly(bits) => bits_text(bits),
            Size::AtLeast(0) => "0 or more bits".to_string(),
            Size::AtLeast(bits) => format!("at least {}", bits_text(bits)),
        }
    }
}

/// `a 3 bit count`, for `noun` "count".
fn sized_text(bits: u32, noun: &str) -> String {
    format!("{} {bits} bit {noun}", article(bits.into()))
}

fn bytes_text(bits: u32) -> String {
    let bytes = f64::from(bits) / 8.0;
    if bytes == 1.0 {
        "1 byte".to_string()
    } else if bytes.fract() == 0.0 {
        format!("{bytes:.0} bytes")
    } else {
        format!("{bytes:.1} bytes")
    }
}

/// The names in backticks, joined as English: `` `a`, `b` and `c` ``.
fn quoted_list(names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The names of the fields whose size varies.
fn variable_field_names<'f>(schema: &Schema, fields: &'f [Field]) -> Vec<&'f str> {
    fields
        .iter()
        .filter(|field| layout::measure(schema, field.ty).is_ok_and(|measured| measured.variable))
        .map(|field| field.name.as_ref())
        .collect()
}

/// A markdown list item per field, saying how it is sent.
fn field_lines(schema: &Schema, fields: &[Field]) -> Vec<String> {
    fields.iter().map(|field| format!("- `{}`: {}", field.name, type_text(schema, field.ty))).collect()
}

/// How a list or map with these bounds is sent, given how its items are.
fn collection_text(noun: &str, bits: u32, bounds: Bounds, items: &str) -> String {
    match bounds.max {
        Some(max) if max == bounds.min => format!("a {noun} of exactly {max}: {items}"),
        Some(max) => format!("a {noun} of up to {max}: {}, then {items}", sized_text(bits, "count")),
        None => format!("a {noun} with no bound: a count of at least 3 bits, then {items}"),
    }
}

/// How a value of type `ty` is sent, in words.
pub(crate) fn type_text(schema: &Schema, ty: TypeId) -> String {
    let Ok(measured) = layout::measure(schema, ty) else { return DOES_NOT_LAY_OUT.to_string() };
    let Measure { bits, min_bits, variable, per_item, item_varies } = measured;
    match schema.ty(ty) {
        &Type::Array { bounds, .. } => {
            let items = match per_item {
                Some(item) => format!("{} per item", Size::new(item, item_varies).text()),
                None => "its items packed together in chunks".to_string(),
            };
            collection_text("list", bits, bounds, &items)
        }
        &Type::Map { bounds, .. } => {
            let items = format!("{} per entry", Size::new(per_item.unwrap_or(0), item_varies).text());
            collection_text("map", bits, bounds, &items)
        }
        Type::Text(bounds) | Type::Buffer(bounds) => match bounds.max {
            Some(1) if bounds.min == 1 => "exactly 1 byte, in the byte section".to_string(),
            Some(max) if max == bounds.min => format!("exactly {max} bytes, in the byte section"),
            Some(_) => format!("{}, then its bytes in the byte section", sized_text(bits, "length")),
            None => "a length of at least 4 bits, then its bytes in the byte section".to_string(),
        },
        Type::Ascii(bounds) => match bounds.max {
            Some(max) if max == bounds.min => {
                format!("exactly {max} characters in {} bytes, in the byte section", layout::ascii_bytes(max))
            }
            Some(_) => format!("{}, then 7 bits a character in the byte section", sized_text(bits, "length")),
            None => "a length of at least 4 bits, then 7 bits a character in the byte section".to_string(),
        },
        Type::Instance { .. } | Type::Handle => "no bits; it is sent beside the frame as an InstanceHandle".to_string(),
        Type::Union(_) => format!("{}, then the chosen variant's fields", sized_text(bits, "variant tag")),
        Type::Optional(inner) if matches!(schema.ty(*inner), Type::Union(_)) => {
            format!("{}, 0 for nil, then the chosen variant's fields", sized_text(bits, "variant tag"))
        }
        Type::Optional(inner) => format!("a presence bit; when present, {}", type_text(schema, *inner)),
        Type::Enum(id) => format!("{}, one of {} names", bits_text(bits), schema.enumeration(*id).values.len()),
        Type::Struct(id) if variable => {
            let variable_fields = quoted_list(&variable_field_names(schema, &schema.structure(*id).fields));
            if min_bits == 0 {
                format!("no bits of its own; its size is what {variable_fields} take")
            } else {
                format!("at least {}, more with {variable_fields}", bits_text(min_bits))
            }
        }
        Type::Bool
        | Type::Int { .. }
        | Type::Float { .. }
        | Type::Vector { .. }
        | Type::Real { .. }
        | Type::RealVector
        | Type::Rotation { .. }
        | Type::Unit { .. }
        | Type::CFrame { .. }
        | Type::Struct(_) => {
            if variable {
                format!("at least {}", bits_text(min_bits))
            } else if min_bits == 0 {
                "no bits".to_string()
            } else {
                bits_text(min_bits)
            }
        }
    }
}

/// The fewest bits a message takes, its id included.
pub(crate) fn message_min_bits(layout: &Layout, message: &EventLayout) -> u32 {
    layout.node(message.node).min_bits
}

/// Hover text for one message: its size, then a line per field.
pub(crate) fn message_text(schema: &Schema, layout: &Layout, message: &EventLayout) -> String {
    let declared = &schema.events[message.event];
    let total = message_min_bits(layout, message);
    let id_text = format!("the {} bit id included", message.code_bits);
    let mut lines = if layout::varies(layout, message.node) {
        let variable_fields = variable_field_names(schema, &declared.fields);
        let variable_fields =
            if variable_fields.is_empty() { "its fields".to_string() } else { quoted_list(&variable_fields) };
        vec![format!(
            "**{}**: at least {} per message, {id_text}; more with {variable_fields}",
            declared.name,
            bits_text(total)
        )]
    } else {
        vec![format!("**{}**: {} per message ({}), {id_text}", declared.name, bits_text(total), bytes_text(total))]
    };
    lines.extend(field_lines(schema, &declared.fields));
    lines.join("\n")
}

/// The laid out messages of the event or function called `name`; a function's request comes
/// before its reply.
pub(crate) fn message_layouts<'l>(schema: &Schema, layout: &'l Layout, name: &str) -> Vec<&'l EventLayout> {
    let mut matched: Vec<&EventLayout> = layout
        .events()
        .map(|(_, message)| message)
        .filter(|message| {
            let declared = &schema.events[message.event];
            match declared.role {
                Role::Message => declared.name == name,
                Role::Request(id) | Role::Reply(id) => schema.function(id).name == name,
            }
        })
        .collect();
    // `false` sorts first, so the reply goes last.
    matched.sort_by_key(|message| matches!(schema.events[message.event].role, Role::Reply(_)));
    matched
}

/// Hover text for the struct, union or enum called `name`: its size, then its fields, its
/// variants or its values.
pub(crate) fn declaration_text(schema: &Schema, name: &str) -> Option<String> {
    if let Some(index) = schema.structs.iter().position(|declared| declared.name == name) {
        return Some(struct_text(schema, name, index));
    }
    if let Some(index) = schema.unions.iter().position(|declared| declared.name == name) {
        return Some(union_text(schema, name, index));
    }
    let index = schema.enums.iter().position(|declared| declared.name == name)?;
    Some(enum_text(schema, name, index))
}

fn struct_text(schema: &Schema, name: &str, index: usize) -> String {
    // Describing a type needs its id, which interning gives, so it is interned in a copy.
    let mut copy = schema.clone();
    let ty = copy.intern(Type::Struct(StructId(index as u32)));
    let mut lines = vec![format!("**{name}**: {}", type_text(&copy, ty))];
    lines.extend(field_lines(&copy, &copy.structs[index].fields));
    lines.join("\n")
}

fn union_text(schema: &Schema, name: &str, index: usize) -> String {
    // Describing a type needs its id, which interning gives, so it is interned in a copy. A
    // variant's fields are described as a struct of them, added to the copy.
    let mut copy = schema.clone();
    let ty = copy.intern(Type::Union(UnionId(index as u32)));
    let mut lines = vec![format!("**{name}**: {}", type_text(&copy, ty))];
    for variant in copy.unions[index].variants.clone() {
        if variant.fields.is_empty() {
            lines.push(format!("- `{}`: no fields", variant.name));
            continue;
        }
        let variant_struct = StructId(copy.structs.len() as u32);
        copy.structs.push(Struct { name: variant.name.clone(), fields: variant.fields });
        let fields = copy.intern(Type::Struct(variant_struct));
        lines.push(format!("- `{}`: {}", variant.name, type_text(&copy, fields)));
    }
    lines.join("\n")
}

fn enum_text(schema: &Schema, name: &str, index: usize) -> String {
    // Describing a type needs its id, which interning gives, so it is interned in a copy.
    let mut copy = schema.clone();
    let ty = copy.intern(Type::Enum(EnumId(index as u32)));
    let values: Vec<&str> = copy.enums[index].values.iter().map(|value| value.as_ref()).collect();
    let value_list =
        if values.len() <= MAX_LISTED_ENUM_VALUES { format!(": {}", quoted_list(&values)) } else { String::new() };
    format!("**{name}**: {}{value_list}", type_text(&copy, ty))
}

#[cfg(test)]
mod tests {
    use courier_compiler::schema::parse;

    use super::*;

    const SCHEMA: &str = "enum Weapon { Sword, Bow, Axe }
enum Many { M1, M2, M3, M4, M5, M6, M7, M8, M9 }
struct Point { X: u8, Y: u8 }
union Shape { Dot { Size: u8 }, Line }
event Hit from Server { Damage: u8 }
event Say from Client { Text: string, Loud: bool }
event Types from Client {
    Byte: u8, Flag: bool, Maybe: u8?, Upto: u8[..10], Four: u8[4], Any: u8[],
    Fixed: string(4), One: string(1), Short: string(..30), Long: string, Kind: Weapon,
}";

    /// How the field `name` of the event `Types` is sent.
    fn field_text(schema: &Schema, name: &str) -> String {
        let types = schema.events.iter().find(|event| event.name == "Types").expect("the event Types");
        let field = types.fields.iter().find(|field| field.name == name).expect("the field");
        type_text(schema, field.ty)
    }

    #[test]
    fn an_is_written_before_numbers_read_with_a_vowel_sound() {
        for number in [8, 11, 18, 80, 800, 11_000, 18_000_000] {
            assert_eq!(article(number), "an", "{number}");
        }
        for number in [1, 10, 110, 180, 1_100, 1_800] {
            assert_eq!(article(number), "a", "{number}");
        }
    }

    #[test]
    fn each_type_says_how_it_is_sent() {
        let schema = parse(SCHEMA).expect("the schema parses");
        let expected = [
            ("Byte", "8 bits"),
            ("Flag", "1 bit"),
            ("Maybe", "a presence bit; when present, 8 bits"),
            ("Upto", "a list of up to 10: a 4 bit count, then 8 bits per item"),
            ("Four", "a list of exactly 4: 8 bits per item"),
            ("Any", "a list with no bound: a count of at least 3 bits, then 8 bits per item"),
            ("Fixed", "exactly 4 bytes, in the byte section"),
            ("One", "exactly 1 byte, in the byte section"),
            ("Short", "a 5 bit length, then its bytes in the byte section"),
            ("Long", "a length of at least 4 bits, then its bytes in the byte section"),
            ("Kind", "2 bits, one of 3 names"),
        ];
        for (name, text) in expected {
            assert_eq!(field_text(&schema, name), text, "{name}");
        }
    }

    #[test]
    fn a_declaration_says_its_size_then_each_part() {
        let schema = parse(SCHEMA).expect("the schema parses");
        let text = |name| declaration_text(&schema, name).expect("a declaration");
        assert_eq!(text("Point"), "**Point**: 16 bits\n- `X`: 8 bits\n- `Y`: 8 bits");
        assert_eq!(
            text("Shape"),
            "**Shape**: a 1 bit variant tag, then the chosen variant's fields\n- `Dot`: 8 bits\n- `Line`: no fields"
        );
        assert_eq!(text("Weapon"), "**Weapon**: 2 bits, one of 3 names: `Sword`, `Bow` and `Axe`");
        assert_eq!(text("Many"), "**Many**: 4 bits, one of 9 names", "only a short enum lists its names");
        assert_eq!(declaration_text(&schema, "Hit"), None, "an event is not a declaration with a size");
    }

    #[test]
    fn a_message_says_its_size_with_its_id_then_each_field() {
        let schema = parse(SCHEMA).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let [hit] = message_layouts(&schema, &layout, "Hit")[..] else { panic!("one message") };
        assert_eq!(
            message_text(&schema, &layout, hit),
            "**Hit**: 9 bits per message (1.1 bytes), the 1 bit id included\n- `Damage`: 8 bits"
        );
        let [say] = message_layouts(&schema, &layout, "Say")[..] else { panic!("one message") };
        let text = message_text(&schema, &layout, say);
        assert!(text.ends_with("; more with `Text`\n- `Text`: a length of at least 4 bits, then its bytes in the byte section\n- `Loud`: 1 bit"), "{text}");
        assert!(text.starts_with("**Say**: at least "), "{text}");
    }
}
