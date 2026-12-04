//! What a name in a schema is: the name a declaration gives, a field's name, or a type a field
//! uses. It is read from the tokens alone, so it works while the schema does not parse.

use courier_compiler::Span;
use courier_compiler::schema::{DeclarationKind, Field, Keyword, Role, Schema, SpannedToken, Token, TypeId};

/// A declaration found in a file's tokens. `span` is where its name starts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DeclaredName<'s> {
    pub(crate) kind: DeclarationKind,
    pub(crate) name: &'s str,
    pub(crate) span: Span,
}

/// The kind of declaration whose name is the token at `index`, when the token before it is a
/// declaring keyword that is not itself a name: in `event union from`, `union` names the event
/// and declares nothing.
pub(crate) fn declared_kind(tokens: &[SpannedToken], index: usize) -> Option<DeclarationKind> {
    let previous = index.checked_sub(1)?;
    let Token::Keyword(Keyword::Declaration(kind)) = tokens[previous].token else { return None };
    let is_declaring = |spanned: &&SpannedToken| matches!(spanned.token, Token::Keyword(Keyword::Declaration(_)));
    let keywords_before = tokens[..previous].iter().rev().take_while(is_declaring).count();
    (keywords_before % 2 == 0).then_some(kind)
}

/// Whether the token at `index` names a field: a name followed by `:`.
pub(crate) fn is_field_name(tokens: &[SpannedToken], index: usize) -> bool {
    tokens.get(index + 1).is_some_and(|next| next.token == Token::Symbol(":"))
}

/// Every declaration in a file's tokens, in order.
pub(crate) fn declarations<'s>(tokens: &[SpannedToken<'s>]) -> Vec<DeclaredName<'s>> {
    let mut found = Vec::new();
    for (index, SpannedToken { token, span, .. }) in tokens.iter().enumerate().skip(1) {
        if let Some(name) = token.word()
            && let Some(kind) = declared_kind(tokens, index)
        {
            found.push(DeclaredName { kind, name, span: *span });
        }
    }
    found
}

/// How a name is used where it appears.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NameUse<'s> {
    /// The name a declaration gives.
    Declaration { kind: DeclarationKind, name: &'s str },
    /// A field's name, before its `:`.
    Field { owner: FieldOwner<'s>, name: &'s str },
    /// Any other name, such as a type a field uses.
    Type(&'s str),
}

/// What declares a field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FieldOwner<'s> {
    Event(&'s str),
    Struct(&'s str),
    Variant { union: &'s str, variant: &'s str },
    Arguments(&'s str),
    Results(&'s str),
}

/// How the name at `index` is used; `None` when the token is no name.
pub(crate) fn name_use<'s>(tokens: &[SpannedToken<'s>], index: usize) -> Option<NameUse<'s>> {
    let name = tokens[index].token.word()?;
    if let Some(kind) = declared_kind(tokens, index) {
        return Some(NameUse::Declaration { kind, name });
    }
    if is_field_name(tokens, index) {
        return field_owner(tokens, index).map(|owner| NameUse::Field { owner, name });
    }
    Some(NameUse::Type(name))
}

/// What declares the field named at `index`, found by reading the tokens before it: the top level
/// declaration it is in, the variant for a union's field (the name before a `{` one level in), and
/// for a function whether a `->` came first, making it a result.
fn field_owner<'s>(tokens: &[SpannedToken<'s>], index: usize) -> Option<FieldOwner<'s>> {
    let mut declaration: Option<(DeclarationKind, &str)> = None;
    let mut variant = None;
    let mut in_results = false;
    let mut depth = 0;
    for before in 0..index {
        match tokens[before].token {
            Token::Keyword(Keyword::Declaration(_)) if depth == 0 => {
                if let Some(kind) = declared_kind(tokens, before + 1)
                    && let Some(name) = tokens.get(before + 1).and_then(|next| next.token.word())
                {
                    declaration = Some((kind, name));
                    variant = None;
                    in_results = false;
                }
            }
            Token::Symbol("{") => {
                if depth == 1
                    && let Some(name) = before.checked_sub(1).and_then(|previous| tokens[previous].token.word())
                {
                    variant = Some(name);
                }
                depth += 1;
            }
            Token::Symbol("}") => depth -= 1,
            Token::Symbol("->") if depth == 0 => in_results = true,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) | Token::End => {}
        }
    }
    let (kind, name) = declaration?;
    match kind {
        DeclarationKind::Event => Some(FieldOwner::Event(name)),
        DeclarationKind::Struct => Some(FieldOwner::Struct(name)),
        DeclarationKind::Union => Some(FieldOwner::Variant { union: name, variant: variant? }),
        DeclarationKind::Function if in_results => Some(FieldOwner::Results(name)),
        DeclarationKind::Function => Some(FieldOwner::Arguments(name)),
        DeclarationKind::Enum => None,
    }
}

/// The fields `owner` declares, in the parsed schema.
fn owner_fields<'a>(schema: &'a Schema, owner: FieldOwner) -> Option<&'a [Field<'a>]> {
    match owner {
        FieldOwner::Event(name) => schema
            .events
            .iter()
            .find(|event| event.name == name && event.role == Role::Message)
            .map(|event| event.fields.as_slice()),
        FieldOwner::Struct(name) => {
            schema.structs.iter().find(|declared| declared.name == name).map(|declared| declared.fields.as_slice())
        }
        FieldOwner::Variant { union, variant } => schema
            .unions
            .iter()
            .find(|declared| declared.name == union)?
            .variants
            .iter()
            .find(|declared| declared.name == variant)
            .map(|declared| declared.fields.as_slice()),
        FieldOwner::Arguments(name) => {
            schema.functions.iter().find(|function| function.name == name).map(|function| function.arguments.as_slice())
        }
        FieldOwner::Results(name) => {
            schema.functions.iter().find(|function| function.name == name).map(|function| function.results.as_slice())
        }
    }
}

/// The index of the field name whose type holds the token at `index`: the name before the nearest
/// `:` behind it, looking no further back than a brace.
pub(crate) fn enclosing_field(tokens: &[SpannedToken], index: usize) -> Option<usize> {
    for before in (1..index).rev() {
        let token = tokens[before].token;
        if token == Token::Symbol(":") {
            return tokens[before - 1].token.word().is_some().then_some(before - 1);
        }
        if matches!(token, Token::Symbol("{" | "}")) {
            return None;
        }
    }
    None
}

/// The type of the field named at `index`.
pub(crate) fn field_type(schema: &Schema, tokens: &[SpannedToken], index: usize) -> Option<TypeId> {
    let Some(NameUse::Field { owner, name }) = name_use(tokens, index) else { return None };
    owner_fields(schema, owner)?.iter().find(|field| field.name == name).map(|field| field.ty)
}

#[cfg(test)]
mod tests {
    use courier_compiler::schema::{Type, parse, tokenize};

    use super::*;

    const SCHEMA: &str = "struct Point { X: u8 }\nunion Shape { Dot { Size: u8 }, Line }\nevent Hit from Server { At: Point, Items: u8[..4] }\nfunction Ask from Client { Question: u8 } -> { Answer: u16 }";

    /// The index of the `nth` token spelled `word`, from 0.
    fn find(tokens: &[SpannedToken], word: &str, nth: usize) -> usize {
        let mut found = tokens.iter().enumerate().filter(|(_, spanned)| spanned.token.word() == Some(word));
        found.nth(nth).map(|(index, _)| index).expect("the word is in the schema")
    }

    #[test]
    fn each_declaration_is_found_with_its_kind_and_where_its_name_starts() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let found: Vec<(DeclarationKind, &str, u32, u32)> = declarations(&tokens)
            .iter()
            .map(|declared| (declared.kind, declared.name, declared.span.line, declared.span.column))
            .collect();
        let expected = [
            (DeclarationKind::Struct, "Point", 1, 8),
            (DeclarationKind::Union, "Shape", 2, 7),
            (DeclarationKind::Event, "Hit", 3, 7),
            (DeclarationKind::Function, "Ask", 4, 10),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn a_field_name_knows_what_declares_it() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let use_of = |word: &str| name_use(&tokens, find(&tokens, word, 0));
        assert_eq!(use_of("X"), Some(NameUse::Field { owner: FieldOwner::Struct("Point"), name: "X" }));
        let size = FieldOwner::Variant { union: "Shape", variant: "Dot" };
        assert_eq!(use_of("Size"), Some(NameUse::Field { owner: size, name: "Size" }));
        assert_eq!(use_of("At"), Some(NameUse::Field { owner: FieldOwner::Event("Hit"), name: "At" }));
        assert_eq!(use_of("Question"), Some(NameUse::Field { owner: FieldOwner::Arguments("Ask"), name: "Question" }));
        assert_eq!(use_of("Answer"), Some(NameUse::Field { owner: FieldOwner::Results("Ask"), name: "Answer" }));
    }

    #[test]
    fn a_keyword_may_name_a_declaration() {
        let tokens = tokenize("event union from Server { X: u8 }").expect("the schema tokenizes");
        let found: Vec<(DeclarationKind, &str)> =
            declarations(&tokens).iter().map(|declared| (declared.kind, declared.name)).collect();
        assert_eq!(found, [(DeclarationKind::Event, "union")]);
        let field = NameUse::Field { owner: FieldOwner::Event("union"), name: "X" };
        assert_eq!(name_use(&tokens, find(&tokens, "X", 0)), Some(field));
    }

    #[test]
    fn a_declared_name_and_a_type_name_are_told_apart() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let declared = name_use(&tokens, find(&tokens, "Point", 0));
        assert_eq!(declared, Some(NameUse::Declaration { kind: DeclarationKind::Struct, name: "Point" }));
        assert_eq!(name_use(&tokens, find(&tokens, "Point", 1)), Some(NameUse::Type("Point")));
        assert_eq!(name_use(&tokens, find(&tokens, "Line", 0)), Some(NameUse::Type("Line")), "a variant has no `:`");
    }

    #[test]
    fn a_token_in_a_fields_type_finds_the_field_but_not_past_a_brace() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let bound = tokens.iter().position(|spanned| spanned.token == Token::Number(4.0)).expect("the bound");
        assert_eq!(enclosing_field(&tokens, bound), Some(find(&tokens, "Items", 0)));
        let line = find(&tokens, "Line", 0);
        assert_eq!(enclosing_field(&tokens, line), None, "the variant comes after the brace closing Dot");
    }

    #[test]
    fn a_field_name_gives_its_type() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let schema = parse(SCHEMA).expect("the schema parses");
        let answer = field_type(&schema, &tokens, find(&tokens, "Answer", 0)).expect("a field's type");
        assert!(matches!(schema.ty(answer), Type::Int { .. }), "{:?}", schema.ty(answer));
        let reply = schema.functions[0].results[0].ty;
        assert_eq!(answer, reply);
        assert_eq!(field_type(&schema, &tokens, find(&tokens, "Hit", 0)), None, "an event's name is no field");
    }
}
