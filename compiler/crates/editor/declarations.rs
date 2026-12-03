//! What a name in a schema is: the name a declaration gives, a field's name, or a type a field
//! uses. It is read from the tokens alone, so it works while the schema does not parse.

use courier_compiler::Span;
use courier_compiler::schema::{DeclarationKind, Field, Keyword, Role, Schema, Token, TypeId};

/// A declaration found in a file's tokens. `span` is where its name starts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Declaration<'s> {
    pub(crate) kind: DeclarationKind,
    pub(crate) name: &'s str,
    pub(crate) span: Span,
}

/// The kind of declaration whose name is the token at `index`, when the token before it is a
/// declaring keyword.
pub(crate) fn declared_kind(tokens: &[(Token, Span)], index: usize) -> Option<DeclarationKind> {
    let previous = index.checked_sub(1)?;
    let Token::Keyword(Keyword::Declaration(kind)) = tokens[previous].0 else { return None };
    Some(kind)
}

/// Whether the token at `index` names a field: a name followed by `:`.
pub(crate) fn is_field_name(tokens: &[(Token, Span)], index: usize) -> bool {
    tokens.get(index + 1).is_some_and(|(next, _)| *next == Token::Symbol(":"))
}

pub(crate) fn declarations<'s>(tokens: &[(Token<'s>, Span)]) -> Vec<Declaration<'s>> {
    let mut found = Vec::new();
    for (index, (token, span)) in tokens.iter().enumerate().skip(1) {
        if let Some(name) = token.word()
            && let Some(kind) = declared_kind(tokens, index)
        {
            found.push(Declaration { kind, name, span: *span });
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

pub(crate) fn name_use<'s>(tokens: &[(Token<'s>, Span)], index: usize) -> Option<NameUse<'s>> {
    let name = tokens[index].0.word()?;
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
fn field_owner<'s>(tokens: &[(Token<'s>, Span)], index: usize) -> Option<FieldOwner<'s>> {
    let mut declaration: Option<(DeclarationKind, &str)> = None;
    let mut variant = None;
    let mut in_results = false;
    let mut depth = 0;
    for before in 0..index {
        match tokens[before].0 {
            Token::Keyword(Keyword::Declaration(kind)) if depth == 0 => {
                if let Some(name) = tokens.get(before + 1).and_then(|(next, _)| next.word()) {
                    declaration = Some((kind, name));
                    variant = None;
                    in_results = false;
                }
            }
            Token::Symbol("{") => {
                if depth == 1
                    && let Some(name) = before.checked_sub(1).and_then(|previous| tokens[previous].0.word())
                {
                    variant = Some(name);
                }
                depth += 1;
            }
            Token::Symbol("}") => depth -= 1,
            Token::Symbol("->") if depth == 0 => in_results = true,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Text(_) | Token::Symbol(_) | Token::End => {}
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
pub(crate) fn enclosing_field(tokens: &[(Token, Span)], index: usize) -> Option<usize> {
    for before in (1..index).rev() {
        let token = tokens[before].0;
        if token == Token::Symbol(":") {
            return tokens[before - 1].0.word().is_some().then_some(before - 1);
        }
        if matches!(token, Token::Symbol("{" | "}")) {
            return None;
        }
    }
    None
}

pub(crate) fn field_type(schema: &Schema, tokens: &[(Token, Span)], index: usize) -> Option<TypeId> {
    let Some(NameUse::Field { owner, name }) = name_use(tokens, index) else { return None };
    owner_fields(schema, owner)?.iter().find(|field| field.name == name).map(|field| field.ty)
}
