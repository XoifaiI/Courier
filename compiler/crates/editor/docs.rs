//! What the words of the language mean, for hover: each built-in type with how it is written and
//! sent, each sized int, each keyword and each attribute. A word is documented where it is used
//! as itself; a field or declaration named like one is not. Read from the tokens alone, so the
//! docs are there while the schema does not parse.

use courier_compiler::schema::{
    AttributeName, AttributePlace, BuiltInType, COLD_WEIGHT, DeclarationKind, HOT_WEIGHT, Keyword, MAX_BOUND,
    MAX_DEGREES, MAX_WEIGHT, MIN_DEGREES, SizedInt, SpannedToken, Token,
};

use crate::declarations::{declared_kind, enclosing_field, is_attribute_name, is_field_name};

/// How a bounded string, buffer, list or map count is written, shared by their docs.
const BOUNDS: &str = "Bounds: none for any length, `(..N)` for at most N, `(M..N)` for M to N, `(N)` for exactly N";

pub(crate) fn built_in_doc(built_in: BuiltInType) -> String {
    match built_in {
        BuiltInType::Bool => "`bool`: true or false, in 1 bit.".to_string(),
        BuiltInType::Int => "`int(min..max)`: a whole number from `min` to `max`, both included, in the fewest bits that \
            count every value between them. A value outside the range is clamped to it."
            .to_string(),
        BuiltInType::Float => "`float(min..max, step)`: a number from `min` to `max`, sent as the nearest `min + k * step`, \
            in the fewest bits that count those steps."
            .to_string(),
        BuiltInType::F32 => "`f32`: a number at single precision, in 32 bits.".to_string(),
        BuiltInType::F64 => "`f64`: a number at full Luau precision, in 64 bits.".to_string(),
        BuiltInType::Vector => "`vector`: a `Vector3`, each axis an `f32`.\n\n`vector(min..max, step)`: each axis sent like \
            `float(min..max, step)`."
            .to_string(),
        BuiltInType::Vec2 => "`vec2`: a 2D vector (`Vector3` with `Z = 0`), `X` and `Y` each an `f32`.\n\n`vec2(min..max, step)`: `X` and `Y` sent like \
            `float(min..max, step)`."
            .to_string(),
        BuiltInType::Rotation => format!(
            "`rotation(degrees)`: the rotation of a `CFrame`, sent to within `degrees`, from {MIN_DEGREES} to {MAX_DEGREES}."
        ),
        BuiltInType::Unit => format!(
            "`unit(degrees)`: a direction, a `Vector3` of length 1, sent to within `degrees`, from {MIN_DEGREES} to \
             {MAX_DEGREES}."
        ),
        BuiltInType::CFrame => "`cframe(min..max, step, degrees)`: a `CFrame`, its position sent like \
            `vector(min..max, step)` and its rotation like `rotation(degrees)`."
            .to_string(),
        BuiltInType::String => format!("`string`: text, its length in bytes then its bytes.\n\n{BOUNDS}, up to {MAX_BOUND}."),
        BuiltInType::Ascii => {
            format!("`ascii`: text of ASCII characters only, 7 bits a character.\n\n{BOUNDS}, up to {MAX_BOUND}.")
        }
        BuiltInType::Buffer => format!("`buffer`: a Luau buffer, its length then its bytes.\n\n{BOUNDS}, up to {MAX_BOUND}."),
        BuiltInType::Instance => "`Instance` or `Instance(Class)`: a Roblox instance, sent beside the frame rather than in \
            it. One a client sends is checked to be a `Class`. A receiver gets nil for one that did not arrive, such as a \
            part not yet streamed in."
            .to_string(),
        BuiltInType::Handle => {
            "`Handle`: an `InstanceHandle`, passed through as it is rather than resolved to its instance.".to_string()
        }
        BuiltInType::Map => "`map(Key, Value)` or `map(Key, Value, bounds)`: a table from keys to values, the bounds on \
            how many entries. A key is a bool, a number, an enum, a string or ascii; a value is never optional."
            .to_string(),
    }
}

pub(crate) fn sized_int_doc(sized: SizedInt) -> String {
    let SizedInt { is_signed, width } = sized;
    let range = if is_signed {
        format!("{} to {}", -(1i64 << (width - 1)), (1i64 << (width - 1)) - 1)
    } else {
        format!("0 to {}", (1i64 << width) - 1)
    };
    format!(
        "`{sized}`: a whole number from {range}, in {width} bits. A value outside the range wraps, as it is written masked to {width} bits. Any width from 1 to {} can be written.",
        SizedInt::MAX_WIDTH
    )
}

fn keyword_doc(keyword: Keyword) -> &'static str {
    match keyword {
        Keyword::Declaration(DeclarationKind::Enum) => {
            "`enum Name { A, B }`: one of a list of names, a string in Luau, sent as its index."
        }
        Keyword::Declaration(DeclarationKind::Struct) => "`struct Name { Field: Type }`: a table of named fields.",
        Keyword::Declaration(DeclarationKind::Union) => {
            "`union Name { A, B { Field: Type } }`: one of several variants, each with fields of its own. In Luau, its \
             `Kind` field names the variant."
        }
        Keyword::Declaration(DeclarationKind::Event) => {
            "`event Name from Side { Field: Type }`: a message the side fires and the other side handles with `On`."
        }
        Keyword::Declaration(DeclarationKind::Function) => {
            "`function Name from Side { Argument: Type } -> { Result: Type }`: a call the side makes with `Invoke` and \
             the other side answers with `On`. `Invoke` gives a Future."
        }
        Keyword::From => "`from Server` or `from Client`: the side that sends the event or makes the call.",
        Keyword::Unreliable => {
            "`unreliable`: sent on the unreliable remote, so a message may be lost or arrive out of order, for state \
             where only the latest value matters. It cannot hold an instance or be `@delta`."
        }
        Keyword::Side(_) => "The side that sends: `Server`, or `Client`, any player's game.",
    }
}

fn attribute_doc(attribute: AttributeName) -> String {
    let place = match attribute {
        AttributeName::Utf8 => "Written after a string field's type, or a list or optional of strings.",
        AttributeName::Finite => {
            "Written after an `f32`, `f64`, `vector` or `vec2` field's type, or a list or optional of them."
        }
        AttributeName::Deep => "Written after a list field's type together with `@soa`.",
        AttributeName::View => "Written after a list field's type on an event (not in a struct, union or function).",
        AttributeName::Delta => "Written after a reliable event's side (not a function or `@batch` event).",
        AttributeName::Sync => "Written after an event's side (not a function).",
        AttributeName::Batch => "Written after an event's side (not a function or `@delta` event).",
        _ => match attribute.place() {
            AttributePlace::Field => "Written after a list field's type.",
            AttributePlace::Event => "Written after an event's or function's side.",
        },
    };
    let detail = match attribute {
        AttributeName::Weight => format!(
            " `@weight(N)` takes a weight up to {MAX_WEIGHT}; an event with none weighs 1, `@hot` {HOT_WEIGHT} and \
             `@cold` {COLD_WEIGHT}. Heavier events get shorter ids."
        ),
        AttributeName::Hot | AttributeName::Cold => " Ids are shorter for events sent more often.".to_string(),
        AttributeName::Batch => {
            " Fixed-size whole-byte events also pack into one wire batch (tag, count, then byte-aligned items)."
                .to_string()
        }
        AttributeName::Sorted
        | AttributeName::Distinct
        | AttributeName::Soa
        | AttributeName::Deep
        | AttributeName::View
        | AttributeName::Aligned
        | AttributeName::Delta
        | AttributeName::Sync => String::new(),
        AttributeName::Utf8 | AttributeName::Finite => {
            " `Fire` raises an error on a value that fails it, and the server refuses a client's message with one."
                .to_string()
        }
    };
    format!("`@{attribute}`: {}. {place}{detail}", attribute.summary())
}

/// The doc of the word at `index`, when it is a built-in type, a sized int, a keyword or an
/// attribute used as itself.
pub(crate) fn word_doc(tokens: &[SpannedToken], index: usize) -> Option<String> {
    let word = tokens[index].token.word()?;
    if is_field_name(tokens, index) || declared_kind(tokens, index).is_some() {
        return None;
    }
    if is_attribute_name(tokens, index) {
        return AttributeName::from_text(word).map(attribute_doc);
    }
    // A keyword in a field's type, as in `X: event`, is a type's name, not the keyword.
    let in_field_type = enclosing_field(tokens, index).is_some();
    if let Token::Keyword(keyword) = tokens[index].token
        && !in_field_type
    {
        return Some(keyword_doc(keyword).to_string());
    }
    if !in_field_type {
        return None;
    }
    if let Some(built_in) = BuiltInType::from_text(word) {
        return Some(built_in_doc(built_in));
    }
    SizedInt::parse(word).filter(|sized| sized.is_supported()).map(sized_int_doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use courier_compiler::schema::tokenize;

    fn doc_of(text: &str, word: &str) -> Option<String> {
        let tokens = tokenize(text).expect("tokens");
        let index = tokens.iter().rposition(|spanned| spanned.token.word() == Some(word)).expect("the word");
        word_doc(&tokens, index)
    }

    #[test]
    fn each_word_of_the_language_has_a_doc_where_it_is_used_as_itself() {
        let text =
            "event Hit from Client unreliable @hot { A: u12, B: int(0..9), C: Weapon[] @sorted, D: Instance(Part) }";
        assert!(doc_of(text, "event").is_some_and(|doc| doc.starts_with("`event Name from Side")));
        assert!(doc_of(text, "from").is_some_and(|doc| doc.contains("the side that sends")));
        assert!(doc_of(text, "unreliable").is_some_and(|doc| doc.contains("may be lost")));
        assert!(doc_of(text, "hot").is_some_and(|doc| doc.starts_with("`@hot`")));
        assert!(doc_of(text, "sorted").is_some_and(|doc| doc.contains("gaps")));
        assert_eq!(
            doc_of(text, "u12").as_deref(),
            Some(
                "`u12`: a whole number from 0 to 4095, in 12 bits. A value outside the range wraps, as it is written masked to 12 bits. Any width from 1 to 32 can be written."
            )
        );
        assert!(doc_of(text, "int").is_some_and(|doc| doc.contains("clamped")));
        assert!(doc_of(text, "Instance").is_some_and(|doc| doc.contains("streamed")));
        assert_eq!(doc_of(text, "Hit"), None, "a declared name");
        assert_eq!(doc_of(text, "Weapon"), None, "a type the schema declares");
        assert_eq!(doc_of("struct S { from: u8, int: u8 }", "from"), None, "a field named like a keyword");
        assert_eq!(doc_of("struct S { int: u8 }", "int"), None, "a field named like a type");
        assert_eq!(doc_of("struct S { A: u33 }", "u33"), None, "a width the compiler refuses");
    }

    #[test]
    fn every_built_in_type_keyword_and_attribute_is_documented_without_stray_indent() {
        for built_in in BuiltInType::ALL {
            assert!(!built_in_doc(built_in).contains("  "), "{built_in}");
        }
        for keyword in Keyword::ALL {
            assert!(!keyword_doc(keyword).contains("  "), "{keyword}");
        }
        for attribute in AttributeName::ALL {
            assert!(!attribute_doc(attribute).contains("  "), "{attribute}");
        }
        assert!(attribute_doc(AttributeName::Finite).contains("`vec2`"));
        assert!(attribute_doc(AttributeName::Batch).contains("wire batch"));
        assert!(attribute_doc(AttributeName::Sync).contains("not a function"));
        assert!(attribute_doc(AttributeName::Delta).contains("reliable event"));
    }
}
