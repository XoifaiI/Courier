//! What a name in a schema is: the name a declaration gives, a field's name, an enum's value or a
//! union's variant, an instance's class, or a type a field uses. It is read from the tokens alone,
//! so it works while the schema does not parse.

use courier_compiler::Span;
use courier_compiler::schema::{
    BuiltInType, DeclarationKind, Field, Keyword, Role, Schema, SpannedToken, Token, TypeId,
};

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

/// A token of a unit: the index of its file, and its index among that file's tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnitToken {
    pub(crate) file: usize,
    pub(crate) index: usize,
}

/// The token where the unit first declares `name`.
pub(crate) fn declared_name_token(tokens: &[Vec<SpannedToken>], name: &str) -> Option<UnitToken> {
    tokens.iter().enumerate().find_map(|(file, file_tokens)| {
        let index = (1..file_tokens.len()).find(|&index| {
            file_tokens[index].token.word() == Some(name) && declared_kind(file_tokens, index).is_some()
        })?;
        Some(UnitToken { file, index })
    })
}

/// The index of the last token of the field type that starts at `start`. The type ends before the
/// next `,` outside its `(` and `[`, `}`, `@` (its attributes) or end of file, or before a `)` that
/// does not close a `(` of its own.
pub(crate) fn type_end(tokens: &[SpannedToken], start: usize) -> usize {
    let mut depth = 0;
    let mut last = start;
    for (index, SpannedToken { token, .. }) in tokens.iter().enumerate().skip(start) {
        match token {
            Token::Symbol("(" | "[") => depth += 1,
            Token::Symbol(")" | "]") if depth > 0 => depth -= 1,
            // Inside `(` or `[`, a comma separates the type's arguments, as in `float(0..1, 0.5)`.
            Token::Symbol(",") if depth > 0 => {}
            Token::Symbol("," | "}" | ")" | "@") | Token::End => break,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) => {}
        }
        last = index;
    }
    last
}

/// The index of the last token of the attributes that follow the token at `last`, such as
/// `@sorted @distinct` or `@weight(2)`, or `last` when none do.
pub(crate) fn attributes_end(tokens: &[SpannedToken], mut last: usize) -> usize {
    while tokens.get(last + 1).is_some_and(|next| next.token == Token::Symbol("@"))
        && tokens.get(last + 2).is_some_and(|name| name.token.word().is_some())
    {
        last += 2;
        if tokens.get(last + 1).is_some_and(|next| next.token == Token::Symbol("(")) {
            let close = tokens[last + 1..].iter().position(|spanned| spanned.token == Token::Symbol(")"));
            let Some(close) = close else { return tokens.len().saturating_sub(1) };
            last += 1 + close;
        }
    }
    last
}

/// Whether the token at `index` names a field: a name followed by `:`.
pub(crate) fn is_field_name(tokens: &[SpannedToken], index: usize) -> bool {
    tokens.get(index + 1).is_some_and(|next| next.token == Token::Symbol(":"))
}

/// Whether the name at `index` is the Roblox class of an `Instance(Class)`, which names no
/// declaration even when one has its name.
pub(crate) fn is_instance_class(tokens: &[SpannedToken], index: usize) -> bool {
    index >= 2
        && tokens[index - 1].token == Token::Symbol("(")
        && tokens[index - 2].token.word() == Some(BuiltInType::Instance.text())
}

/// Whether the token at `index` is the name of an attribute, right after `@`.
pub(crate) fn is_attribute_name(tokens: &[SpannedToken], index: usize) -> bool {
    index > 0 && tokens[index - 1].token == Token::Symbol("@")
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
    /// An enum's value or a union's variant, where it is declared: `kind` is the enum's or
    /// union's, and `owner` its name.
    Member { kind: DeclarationKind, owner: &'s str, name: &'s str },
    /// The Roblox class of an `Instance(Class)`.
    InstanceClass,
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

/// How the name at `index` is used; `None` when the token is no name. To ask of every token,
/// `name_uses` reads the file once.
pub(crate) fn name_use<'s>(tokens: &[SpannedToken<'s>], index: usize) -> Option<NameUse<'s>> {
    name_use_in(tokens, index, || Context::at(tokens, index))
}

/// How each token is used, as `name_use` says, in one pass over the tokens.
pub(crate) fn name_uses<'s>(tokens: &[SpannedToken<'s>]) -> Vec<Option<NameUse<'s>>> {
    let mut context = Context::START;
    (0..tokens.len())
        .map(|index| {
            let found = name_use_in(tokens, index, || context);
            context.pass(tokens, index);
            found
        })
        .collect()
}

/// How the name at `index` is used, given the `context` it is in when that is needed.
fn name_use_in<'s>(
    tokens: &[SpannedToken<'s>],
    index: usize,
    context: impl FnOnce() -> Context<'s>,
) -> Option<NameUse<'s>> {
    let name = tokens[index].token.word()?;
    if is_attribute_name(tokens, index) {
        return None;
    }
    if let Some(kind) = declared_kind(tokens, index) {
        return Some(NameUse::Declaration { kind, name });
    }
    if is_field_name(tokens, index) {
        return field_owner(context()).map(|owner| NameUse::Field { owner, name });
    }
    if is_instance_class(tokens, index) {
        return Some(NameUse::InstanceClass);
    }
    if let Some((kind, owner)) = member_owner(context()) {
        return Some(NameUse::Member { kind, owner, name });
    }
    Some(NameUse::Type(name))
}

/// Where a token is, read from the tokens before it: the top level declaration it is in, the
/// variant for a token in a union variant's fields (the name before a `{` one level in), whether a
/// function's `->` came first, and how many braces are open.
#[derive(Debug, Clone, Copy)]
struct Context<'s> {
    declaration: Option<(DeclarationKind, &'s str)>,
    variant: Option<&'s str>,
    in_results: bool,
    depth: usize,
}

impl<'s> Context<'s> {
    /// Where the first token is.
    const START: Context<'static> = Context { declaration: None, variant: None, in_results: false, depth: 0 };

    /// Where the token at `index` is.
    fn at(tokens: &[SpannedToken<'s>], index: usize) -> Context<'s> {
        let mut context = Context::START;
        for before in 0..index {
            context.pass(tokens, before);
        }
        context
    }

    /// Moves past the token at `index`, to where the next one is.
    fn pass(&mut self, tokens: &[SpannedToken<'s>], index: usize) {
        match tokens[index].token {
            Token::Keyword(Keyword::Declaration(_)) if self.depth == 0 => {
                if let Some(kind) = declared_kind(tokens, index + 1)
                    && let Some(name) = tokens.get(index + 1).and_then(|next| next.token.word())
                {
                    self.declaration = Some((kind, name));
                    self.variant = None;
                    self.in_results = false;
                }
            }
            Token::Symbol("{") => {
                if self.depth == 1
                    && let Some(name) = index.checked_sub(1).and_then(|previous| tokens[previous].token.word())
                {
                    self.variant = Some(name);
                }
                self.depth += 1;
            }
            Token::Symbol("}") => self.depth = self.depth.saturating_sub(1),
            Token::Symbol("->") if self.depth == 0 => self.in_results = true,
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) | Token::End => {}
        }
    }
}

/// What declares a field named in `context`.
fn field_owner(context: Context<'_>) -> Option<FieldOwner<'_>> {
    let Context { declaration, variant, in_results, .. } = context;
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

/// The enum or union whose value or variant a name in `context` is: a name directly inside its
/// braces that names no field.
fn member_owner(context: Context<'_>) -> Option<(DeclarationKind, &str)> {
    let Context { declaration, depth, .. } = context;
    let (kind, name) = declaration?;
    (depth == 1 && matches!(kind, DeclarationKind::Enum | DeclarationKind::Union)).then_some((kind, name))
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

/// The type of the field `owner` declares as `name`, in the parsed schema.
pub(crate) fn field_type(schema: &Schema, owner: FieldOwner, name: &str) -> Option<TypeId> {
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
        let line = NameUse::Member { kind: DeclarationKind::Union, owner: "Shape", name: "Line" };
        assert_eq!(name_use(&tokens, find(&tokens, "Line", 0)), Some(line), "a variant has no `:`");
        let enum_value = tokenize("enum W { Sword, Bow }").expect("the schema tokenizes");
        let bow = NameUse::Member { kind: DeclarationKind::Enum, owner: "W", name: "Bow" };
        assert_eq!(name_use(&enum_value, find(&enum_value, "Bow", 0)), Some(bow));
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
        let Some(NameUse::Field { owner, name }) = name_use(&tokens, find(&tokens, "Answer", 0)) else {
            panic!("`Answer` names a field")
        };
        let answer = field_type(&schema, owner, name).expect("a field's type");
        assert!(matches!(schema.ty(answer), Type::Int { .. }), "{:?}", schema.ty(answer));
        let reply = schema.functions[0].results[0].ty;
        assert_eq!(answer, reply);
        assert_eq!(field_type(&schema, owner, "Missing"), None, "a name the owner does not declare");
    }

    #[test]
    fn one_pass_finds_what_each_token_alone_does() {
        let tokens = tokenize(SCHEMA).expect("the schema tokenizes");
        let each: Vec<Option<NameUse>> = (0..tokens.len()).map(|index| name_use(&tokens, index)).collect();
        assert_eq!(name_uses(&tokens), each);
    }
}
