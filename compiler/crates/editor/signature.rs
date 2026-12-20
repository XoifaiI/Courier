//! Signature help: inside a built-in type's parentheses, what it takes and which argument the
//! cursor is in. Read from the tokens alone, so it works while the schema does not parse.

use courier_compiler::schema::{BuiltInType, MAX_BOUND, MAX_DEGREES, MIN_DEGREES, SpannedToken, Token, tokenize};
use lsp_types::{
    Documentation, MarkupContent, MarkupKind, ParameterInformation, ParameterLabel, Position, SignatureHelp,
    SignatureInformation,
};

use crate::docs::built_in_doc;
use crate::source::{span_at, token_width};

/// The characters that make the editor ask for signature help.
pub const SIGNATURE_TRIGGER_CHARACTERS: [&str; 2] = ["(", ","];

/// One argument a built-in type takes in its parentheses.
struct Parameter {
    /// The argument as written.
    written: &'static str,
    /// What it is.
    what: &'static str,
    /// The limit the compiler holds it to, if it has one.
    limit: Option<Limit>,
}

/// A limit the compiler holds an argument to.
enum Limit {
    Degrees,
    Bound,
}

impl Parameter {
    const fn new(written: &'static str, what: &'static str) -> Parameter {
        Parameter { written, what, limit: None }
    }

    /// What the argument is, with its limit.
    fn doc(&self) -> String {
        match self.limit {
            Some(Limit::Degrees) => format!("{}, from {MIN_DEGREES} to {MAX_DEGREES}", self.what),
            Some(Limit::Bound) => format!("{}, up to {MAX_BOUND}", self.what),
            None => self.what.to_string(),
        }
    }
}

/// What `built_in` takes in its parentheses.
fn parameters(built_in: BuiltInType) -> &'static [Parameter] {
    const RANGE: Parameter = Parameter::new("min..max", "the lowest and highest value, both included");
    const STEP: Parameter = Parameter::new("step", "the gap between two values sent, above 0 and at most max - min");
    const DEGREES: Parameter = Parameter {
        limit: Some(Limit::Degrees),
        ..Parameter::new("degrees", "how far from the value it may arrive, in degrees")
    };
    const BOUNDS: Parameter = Parameter {
        limit: Some(Limit::Bound),
        ..Parameter::new("bounds", "`..N` for at most N, `M..N` for M to N, `N` for exactly N")
    };
    const KEY: Parameter = Parameter::new("Key", "a bool, a number, an enum, a string or ascii");
    const VALUE: Parameter = Parameter::new("Value", "any type but an optional");
    const CLASS: Parameter = Parameter::new("Class", "the Roblox class an instance a client sends must be");
    match built_in {
        BuiltInType::Int => &[RANGE],
        BuiltInType::Float | BuiltInType::Vector | BuiltInType::Vec2 => &[RANGE, STEP],
        BuiltInType::Rotation | BuiltInType::Unit => &[DEGREES],
        BuiltInType::CFrame => &[RANGE, STEP, DEGREES],
        BuiltInType::String | BuiltInType::Ascii | BuiltInType::Buffer => &[BOUNDS],
        BuiltInType::Map => &[KEY, VALUE, BOUNDS],
        BuiltInType::Instance => &[CLASS],
        BuiltInType::Bool | BuiltInType::F32 | BuiltInType::F64 | BuiltInType::Handle => &[],
    }
}

/// The built-in type whose `(` is the innermost one open before the token at `end`, and how many
/// of its arguments come before the cursor.
fn open_call(tokens: &[SpannedToken], end: usize) -> Option<(BuiltInType, u32)> {
    let mut closed = 0usize;
    let mut commas = 0u32;
    for index in (0..end).rev() {
        match tokens[index].token {
            Token::Symbol(")" | "]") => closed += 1,
            Token::Symbol("(" | "[") if closed > 0 => closed -= 1,
            Token::Symbol(",") if closed == 0 => commas += 1,
            Token::Symbol("(") => {
                let built_in = BuiltInType::from_text(tokens.get(index.checked_sub(1)?)?.token.word()?)?;
                return Some((built_in, commas));
            }
            Token::Symbol("{" | "}" | ":" | "[") => return None,
            _ => {}
        }
    }
    None
}

/// Signature help at `position` in `text`, when the cursor is inside a built-in type's
/// parentheses.
pub fn signature_help(text: &str, position: Position) -> Option<SignatureHelp> {
    let tokens = tokenize(text).ok()?;
    let cursor = span_at(text, position);
    let ends_before = |spanned: &SpannedToken| {
        (spanned.span.line, spanned.span.column + token_width(spanned)) <= (cursor.line, cursor.column)
            && spanned.token != Token::End
    };
    let end = tokens.iter().take_while(|spanned| ends_before(spanned)).count();
    let (built_in, commas) = open_call(&tokens, end)?;
    let arguments = parameters(built_in);
    let last = (arguments.len() as u32).checked_sub(1)?;
    // Extra commas are a mistake the compiler reports; the help stays on the last argument.
    let active = commas.min(last);
    let names: Vec<&str> = arguments.iter().map(|argument| argument.written).collect();
    let label = format!("{built_in}({})", names.join(", "));
    let parameters = arguments
        .iter()
        .map(|argument| ParameterInformation {
            label: ParameterLabel::Simple(argument.written.to_string()),
            documentation: Some(Documentation::String(argument.doc())),
        })
        .collect();
    let documentation = MarkupContent { kind: MarkupKind::Markdown, value: built_in_doc(built_in) };
    Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label,
            documentation: Some(Documentation::MarkupContent(documentation)),
            parameters: Some(parameters),
            active_parameter: Some(active),
        }],
        active_signature: Some(0),
        active_parameter: Some(active),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The signature and active argument with the cursor at the end of `text`.
    fn help_at_end(text: &str) -> Option<(String, u32)> {
        let help = signature_help(text, Position::new(0, text.len() as u32))?;
        Some((help.signatures[0].label.clone(), help.active_parameter?))
    }

    #[test]
    fn inside_a_types_parentheses_its_signature_shows_with_the_argument_at_the_cursor() {
        let at = |text: &str| help_at_end(&format!("event A from Server {{ X: {text}"));
        assert_eq!(at("int("), Some(("int(min..max)".into(), 0)));
        assert_eq!(at("cframe(-10..10, 0.1, "), Some(("cframe(min..max, step, degrees)".into(), 2)));
        assert_eq!(at("map(string(..8), "), Some(("map(Key, Value, bounds)".into(), 1)), "the inner call is closed");
        assert_eq!(at("map(string("), Some(("string(bounds)".into(), 0)), "the innermost open call");
        assert_eq!(at("map(u8[..4"), None, "inside a list's brackets");
        assert_eq!(at("int(0..9) "), None, "after the call closed");
        assert_eq!(at("Weapon("), None);
        assert_eq!(at("int(0..9, 1, "), Some(("int(min..max)".into(), 0)), "extra arguments stay on the last");
    }

    #[test]
    fn an_arguments_doc_holds_its_limit() {
        let help = signature_help("X: string(", Position::new(0, 10)).expect("inside string's parentheses");
        let bounds = &help.signatures[0].parameters.as_ref().expect("string takes bounds")[0];
        let Some(Documentation::String(doc)) = &bounds.documentation else { panic!("a plain doc") };
        assert!(doc.ends_with(&format!(", up to {MAX_BOUND}")), "{doc}");
    }
}
