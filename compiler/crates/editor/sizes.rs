//! How each type and message is sent, in words: the size text hover, inlay hints and completion
//! show. Every number in it comes from the compiler's layout, so it matches what courier builds: a
//! type's size from `layout::measure`, which lays out one value of it alone, and what a field's
//! event adds around it, such as a delta event's changed flag, from the event's own layout.

use courier_compiler::layout::{self, EventLayout, Layout, LeafKind, Measure, Shape, Tail};
use courier_compiler::schema::{
    Bounds, EnumId, Field, ListForm, Role, Schema, Struct, StructId, Type, TypeId, UnionId,
};

use crate::declarations::FieldOwner;

/// Hover lists an enum's values when it has at most this many.
const MAX_LISTED_ENUM_VALUES: usize = 8;

/// What hover and inlay hints say of a type the compiler cannot lay out.
pub(crate) const DOES_NOT_LAY_OUT: &str = "does not lay out";

/// A struct, union or enum the schema declares.
#[derive(Debug, Clone, Copy)]
enum DeclaredType {
    Struct(StructId),
    Union(UnionId),
    Enum(EnumId),
}

impl DeclaredType {
    /// The type a field of this declared type has.
    fn ty(self) -> Type<'static> {
        match self {
            DeclaredType::Struct(id) => Type::Struct(id),
            DeclaredType::Union(id) => Type::Union(id),
            DeclaredType::Enum(id) => Type::Enum(id),
        }
    }
}

/// `a` or `an`, whichever goes before `number` read aloud in English: `an` before 8, 80 and the
/// like, and before 11 and 18 and their thousands, millions and so on.
fn article(number: u64) -> &'static str {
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

/// `bits` in bytes, to a tenth: `1 byte`, `3 bytes`, `1.1 bytes`.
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

/// Whether the size of a value of `ty`, laid out alone, depends on the value.
fn is_variable(schema: &Schema, ty: TypeId) -> bool {
    layout::measure(schema, ty).is_ok_and(|measured| measured.variable)
}

/// The names of the fields whose size varies.
fn variable_field_names<'f>(schema: &Schema, fields: &'f [Field]) -> Vec<&'f str> {
    fields.iter().filter(|field| is_variable(schema, field.ty)).map(|field| field.name.as_ref()).collect()
}

/// How a list or map with these bounds is sent, given how its items are. `measured` is the
/// collection's: its head holds only the count, and with no bound its fewest bits are those of the
/// shortest coded count, for no items.
fn collection_text(noun: &str, measured: Measure, bounds: Bounds, items: &str) -> String {
    let count = sized_text(measured.bits, "count");
    match bounds.max {
        Some(max) if max == bounds.min => format!("a {noun} of exactly {max}: {items}"),
        Some(max) if bounds.min > 0 => format!("a {noun} of {} to {max}: {count}, then {items}", bounds.min),
        Some(max) => format!("a {noun} of up to {max}: {count}, then {items}"),
        None => {
            let count_bits = bits_text(measured.min_bits);
            format!("a {noun} with no bound: a count of at least {count_bits}, then {items}")
        }
    }
}

/// Whether the layout pads a list of a fixed count: it starts on a byte, after up to 7 bits of
/// padding. The measure does not say so, but it shows: a fixed list that is not sorted varies in
/// size only when its items do or when it is padded, so one that varies while its items do not
/// is padded. (A chunked list measures no size per item, and is never padded.)
fn is_padded(bounds: Bounds, form: ListForm, measured: Measure) -> bool {
    let is_fixed = bounds.fixed().is_some();
    is_fixed && !form.sorted && measured.per_item.is_some() && measured.variable && !measured.item_varies
}

/// How a list's items are sent. The layout measures each item of a plain list; a sorted list is
/// sent as gaps, and a list of one small value in chunks, so neither has a size per item.
fn list_items_text(form: ListForm, per_item: Option<u32>, item_varies: bool) -> String {
    if form.sorted {
        return "the first item, then the gaps between items".to_string();
    }
    match per_item {
        Some(item) => format!("{} per item", Size::new(item, item_varies).text()),
        None => "its items packed together in chunks".to_string(),
    }
}

/// How a value of type `ty` is sent, in words.
pub(crate) fn type_text(schema: &Schema, ty: TypeId) -> String {
    let Ok(measured) = layout::measure(schema, ty) else { return DOES_NOT_LAY_OUT.to_string() };
    let Measure { bits, min_bits, variable, per_item, item_varies } = measured;
    match schema.ty(ty) {
        &Type::Array { bounds, form, .. } => {
            let mut items = list_items_text(form, per_item, item_varies);
            if is_padded(bounds, form, measured) {
                items.push_str(", starting on a byte");
            }
            collection_text("list", measured, bounds, &items)
        }
        &Type::Map { bounds, .. } => {
            let entry_bits = per_item.expect("the layout measures each entry of a map");
            let items = format!("{} per entry", Size::new(entry_bits, item_varies).text());
            collection_text("map", measured, bounds, &items)
        }
        // With no bound, the fewest bits are those of the shortest coded length, for no bytes.
        Type::String(bounds) | Type::Buffer(bounds) => match bounds.max {
            Some(1) if bounds.min == 1 => "exactly 1 byte, in the byte section".to_string(),
            Some(max) if max == bounds.min => format!("exactly {max} bytes, in the byte section"),
            Some(_) => format!("{}, then its bytes in the byte section", sized_text(bits, "length")),
            None => format!("a length of at least {}, then its bytes in the byte section", bits_text(min_bits)),
        },
        Type::Ascii(bounds) => match bounds.max {
            // Seven bits fit in one byte.
            Some(1) if bounds.min == 1 => "exactly 1 character in 1 byte, in the byte section".to_string(),
            Some(max) if max == bounds.min => {
                format!("exactly {max} characters in {} bytes, in the byte section", layout::ascii_bytes(max))
            }
            Some(_) => format!("{}, then 7 bits a character in the byte section", sized_text(bits, "length")),
            None => {
                format!("a length of at least {}, then 7 bits a character in the byte section", bits_text(min_bits))
            }
        },
        Type::Instance { .. } | Type::Handle => "no bits; it is sent beside the frame as an InstanceHandle".to_string(),
        Type::Union(_) => format!("{}, then the chosen variant's fields", sized_text(bits, "variant tag")),
        Type::Optional(inner) if matches!(schema.ty(*inner), Type::Union(_)) => {
            format!("{}, 0 for nil, then the chosen variant's fields", sized_text(bits, "variant tag"))
        }
        // The layout keeps nil as one more value of the enum's tag, not as a presence bit.
        Type::Optional(inner) if let Type::Enum(id) = schema.ty(*inner) => {
            format!("{}, nil or one of {} names", bits_text(bits), schema.enumeration(*id).values.len())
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

/// A markdown list item per field, saying how it is sent.
fn field_lines(schema: &Schema, fields: &[Field]) -> Vec<String> {
    fields.iter().map(|field| format!("- `{}`: {}", field.name, type_text(schema, field.ty))).collect()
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

/// How a delta event sends a field it leaves out while it is unchanged: behind a `Changed` flag
/// of `flag_bits`, and, for a list that may go by item, a `ByItem` flag of `by_item_bits`.
#[derive(Clone, Copy)]
struct DeltaSend {
    flag_bits: u32,
    by_item_bits: Option<u32>,
}

/// How the layout of `message` sends its field `field`, when the field is one a delta event
/// leaves out while it is unchanged; `None` for a field that is always sent.
fn delta_send(layout: &Layout, message: &EventLayout, field: &str) -> Option<DeltaSend> {
    let node = message.node;
    let Shape::Struct(fields) = layout.shape(layout.node(node).shape) else { return None };
    let shaped = layout.fields(fields).iter().find(|shaped| shaped.name == field)?;
    let Shape::Tail(slot) = layout.shape(shaped.shape) else { return None };
    let Tail::Optional { present, node: inner, delta: true, .. } = *layout.tail(node, *slot) else { return None };
    let by_item = layout.leaves(inner).iter().find(|leaf| leaf.kind == LeafKind::ByItem);
    Some(DeltaSend { flag_bits: layout.leaf(node, present).bits, by_item_bits: by_item.map(|leaf| leaf.bits) })
}

/// How the field `field` of `owner` is sent, as `delta_send` says. Only an event's field can be
/// left out: the parser refuses `@delta` anywhere else.
fn field_delta_send(schema: &Schema, layout: &Layout, owner: FieldOwner, field: &str) -> Option<DeltaSend> {
    let FieldOwner::Event(event) = owner else { return None };
    let message = message_layouts(schema, layout, event).into_iter().next()?;
    delta_send(layout, message, field)
}

/// The bits of the `Changed` flag the field `field` of `owner` is sent behind, if a delta event
/// leaves it out while it is unchanged.
pub(crate) fn field_changed_flag_bits(schema: &Schema, layout: &Layout, owner: FieldOwner, field: &str) -> Option<u32> {
    field_delta_send(schema, layout, owner, field).map(|send| send.flag_bits)
}

/// How a field of type `ty` is sent in its message, in words: as its type is, or after its
/// changed flag when a delta event sends it only when it changed, a list that may go by item
/// saying so.
fn sent_field_text(schema: &Schema, ty: TypeId, delta: Option<DeltaSend>) -> String {
    let Some(DeltaSend { flag_bits, by_item_bits }) = delta else { return type_text(schema, ty) };
    let flag = sized_text(flag_bits, "changed flag");
    match by_item_bits {
        Some(by_item_bits) => format!(
            "{flag}; when changed, {}, then {}; or, at the count last sent, a flag per item and the items that changed",
            sized_text(by_item_bits, "by-item flag"),
            type_text(schema, ty)
        ),
        None => format!("{flag}; when changed, {}", type_text(schema, ty)),
    }
}

/// How the field `field` of `owner`, of type `ty`, is sent in its message, in words.
pub(crate) fn field_text(schema: &Schema, layout: &Layout, owner: FieldOwner, field: &str, ty: TypeId) -> String {
    sent_field_text(schema, ty, field_delta_send(schema, layout, owner, field))
}

/// The fewest bits a message takes, its id included.
pub(crate) fn message_min_bits(layout: &Layout, message: &EventLayout) -> u32 {
    layout.node(message.node).min_bits
}

/// Hover text for one message: its size, then a line per field.
pub(crate) fn message_text(schema: &Schema, layout: &Layout, message: &EventLayout) -> String {
    let declared = &schema.events[message.event];
    let mut field_descriptions = Vec::with_capacity(declared.fields.len());
    let mut variable_fields = Vec::new();
    for field in &declared.fields {
        let delta = delta_send(layout, message, &field.name);
        // A field sent only when it changed varies with it, whatever its type.
        if delta.is_some() || is_variable(schema, field.ty) {
            variable_fields.push(field.name.as_ref());
        }
        field_descriptions.push(format!("- `{}`: {}", field.name, sent_field_text(schema, field.ty, delta)));
    }

    let total = message_min_bits(layout, message);
    let id_text = match message.code_bits {
        0 => "with no id, as no other event shares its remote".to_string(),
        bits => format!("the {bits} bit id included"),
    };
    // An event's floats on bytes after its head take up to 7 bits of padding before them.
    let aligned = layout.tails(message.node).iter().any(|tail| matches!(tail, Tail::Aligned { .. }));
    let mut lines = if aligned && variable_fields.is_empty() {
        vec![format!(
            "**{}**: {total} to {} per message, {id_text}; up to 7 bits before its floats put them on a byte",
            declared.name,
            bits_text(total + 7)
        )]
    } else if layout::varies(layout, message.node) {
        let mut more =
            if variable_fields.is_empty() { "its fields".to_string() } else { quoted_list(&variable_fields) };
        if aligned {
            more.push_str(" and the up to 7 bits before its floats");
        }
        vec![format!("**{}**: at least {} per message, {id_text}; more with {more}", declared.name, bits_text(total))]
    } else {
        vec![format!("**{}**: {} per message ({}), {id_text}", declared.name, bits_text(total), bytes_text(total))]
    };
    lines.extend(field_descriptions);
    lines.join("\n")
}

/// The struct, union or enum called `name`.
fn find_declared_type(schema: &Schema, name: &str) -> Option<DeclaredType> {
    if let Some(index) = schema.structs.iter().position(|declared| declared.name == name) {
        return Some(DeclaredType::Struct(StructId(index as u32)));
    }
    if let Some(index) = schema.unions.iter().position(|declared| declared.name == name) {
        return Some(DeclaredType::Union(UnionId(index as u32)));
    }
    let index = schema.enums.iter().position(|declared| declared.name == name)?;
    Some(DeclaredType::Enum(EnumId(index as u32)))
}

/// Gives every declared struct, union and enum a type id, so the layout can measure it by one
/// even when no field uses it. Interning only adds to `Schema::types`, so the events lay out as
/// before. Call it once, after parsing, before `declaration_size` or `declaration_text`.
pub(crate) fn intern_declared_types(schema: &mut Schema) {
    for index in 0..schema.structs.len() {
        schema.intern(Type::Struct(StructId(index as u32)));
    }
    for index in 0..schema.unions.len() {
        schema.intern(Type::Union(UnionId(index as u32)));
    }
    for index in 0..schema.enums.len() {
        schema.intern(Type::Enum(EnumId(index as u32)));
    }
}

/// How a value of the declared type is sent.
///
/// # Panics
///
/// When the type has no id: `intern_declared_types` gives every declared type one.
fn declared_size(schema: &Schema, declared: DeclaredType) -> String {
    let ty = declared.ty();
    let index = schema.types.iter().position(|existing| *existing == ty);
    let index = index.expect("call intern_declared_types on the schema before asking for a declared type's size");
    type_text(schema, TypeId(index as u32))
}

/// How the struct, union or enum called `name` is sent, as its hover text starts: `24 bits`.
/// The schema has been through `intern_declared_types`.
pub(crate) fn declaration_size(schema: &Schema, name: &str) -> Option<String> {
    let declared = find_declared_type(schema, name)?;
    Some(declared_size(schema, declared))
}

/// A markdown list item per variant of the union, saying how its fields are sent. A variant's
/// fields are measured as a struct of them, and a variant is no struct of the schema, so each is
/// added to one copy of it.
fn variant_lines(schema: &Schema, union: UnionId) -> Vec<String> {
    let mut copy = schema.clone();
    let mut lines = Vec::new();
    for variant in &schema.union(union).variants {
        if variant.fields.is_empty() {
            lines.push(format!("- `{}`: no fields", variant.name));
            continue;
        }
        let variant_struct = StructId(copy.structs.len() as u32);
        copy.structs.push(Struct { name: variant.name.clone(), fields: variant.fields.clone() });
        let ty = copy.intern(Type::Struct(variant_struct));
        lines.push(format!("- `{}`: {}", variant.name, type_text(&copy, ty)));
    }
    lines
}

/// Hover text for the struct, union or enum called `name`: its size, then its fields, its
/// variants or its values. The schema has been through `intern_declared_types`.
pub(crate) fn declaration_text(schema: &Schema, name: &str) -> Option<String> {
    let declared = find_declared_type(schema, name)?;
    let heading = format!("**{name}**: {}", declared_size(schema, declared));
    let text = match declared {
        DeclaredType::Struct(id) => {
            let mut lines = vec![heading];
            lines.extend(field_lines(schema, &schema.structure(id).fields));
            lines.join("\n")
        }
        DeclaredType::Union(id) => {
            let mut lines = vec![heading];
            lines.extend(variant_lines(schema, id));
            lines.join("\n")
        }
        DeclaredType::Enum(id) => {
            let values: Vec<&str> = schema.enumeration(id).values.iter().map(|value| value.as_ref()).collect();
            if values.len() <= MAX_LISTED_ENUM_VALUES {
                format!("{heading}: {}", quoted_list(&values))
            } else {
                heading
            }
        }
    };
    Some(text)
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
event Aim from Client unreliable { At: vector, Turn: f32 }
event Types from Client {
    Byte: u8, Flag: bool, Maybe: u8?, Upto: u8[..10], Four: u8[4], Any: u8[],
    Fixed: string(4), One: string(1), Short: string(..30), Long: string, Kind: Weapon,
    Rising: u8[..10] @sorted, Letter: ascii(1), Letters: ascii(8),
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
            ("Rising", "a list of up to 10: a 4 bit count, then the first item, then the gaps between items"),
            ("Letter", "exactly 1 character in 1 byte, in the byte section"),
            ("Letters", "exactly 8 characters in 7 bytes, in the byte section"),
        ];
        for (name, text) in expected {
            assert_eq!(field_text(&schema, name), text, "{name}");
        }
    }

    #[test]
    fn a_declaration_says_its_size_then_each_part() {
        let mut schema = parse(SCHEMA).expect("the schema parses");
        intern_declared_types(&mut schema);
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
    fn a_message_says_its_size_and_id_then_each_field() {
        let schema = parse(SCHEMA).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let [hit] = message_layouts(&schema, &layout, "Hit")[..] else { panic!("one message") };
        assert_eq!(
            message_text(&schema, &layout, hit),
            "**Hit**: 8 bits per message (1 byte), with no id, as no other event shares its remote\n- `Damage`: 8 bits"
        );
        let [say] = message_layouts(&schema, &layout, "Say")[..] else { panic!("one message") };
        let text = message_text(&schema, &layout, say);
        assert!(text.ends_with("; more with `Text`\n- `Text`: a length of at least 4 bits, then its bytes in the byte section\n- `Loud`: 1 bit"), "{text}");
        assert!(text.starts_with("**Say**: at least "), "{text}");
    }

    #[test]
    fn a_delta_list_says_it_may_send_only_its_changed_items() {
        let schema = parse("event Board from Server @delta { Scores: u16[..8], Flags: bool[..8] }").expect("parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let text = |field: &str| {
            let ty = schema.events[0].fields.iter().find(|shaped| shaped.name == field).expect("the field").ty;
            super::field_text(&schema, &layout, FieldOwner::Event("Board"), field, ty)
        };
        assert_eq!(
            text("Scores"),
            "a 1 bit changed flag; when changed, a 1 bit by-item flag, then a list of up to 8: a 4 bit count, then \
             16 bits per item; or, at the count last sent, a flag per item and the items that changed"
        );
        // A flag per bool costs what the bools do, so a list of them is sent whole.
        assert_eq!(
            text("Flags"),
            "a 1 bit changed flag; when changed, a list of up to 8: a 4 bit count, then 1 bit per item"
        );
    }

    #[test]
    fn a_message_of_aligned_floats_says_the_padding_before_them() {
        let schema = parse(SCHEMA).expect("the schema parses");
        let layout = layout::layout(&schema).expect("the schema lays out");
        let [aim] = message_layouts(&schema, &layout, "Aim")[..] else { panic!("one message") };
        assert_eq!(
            message_text(&schema, &layout, aim),
            "**Aim**: 128 to 135 bits per message, with no id, as no other event shares its remote; up to 7 bits before its floats put them on a byte
- `At`: 96 bits
- `Turn`: 32 bits"
        );
    }
}
