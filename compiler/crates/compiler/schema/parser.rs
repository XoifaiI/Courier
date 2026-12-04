//! Parses and checks a schema, then turns each function into a request and a reply event
//! (`Schema::desugar`).
//!
//! A unit is every schema of one folder, read as one text in the order given, so a type may be
//! used in any file and before it is declared. For that, the tokens are first scanned for every
//! enum, struct and union to give each its id, and only then parsed. The checks that need the
//! whole unit run after parsing (`checks`).
//!
//! ```text
//! Schema   := { Enum | Struct | Union | Event | Function }
//! Enum     := "enum" Name "{" Name { "," Name } [","] "}"
//! Struct   := "struct" Name "{" Field { "," Field } [","] "}"
//! Union    := "union" Name "{" Variant { "," Variant } [","] "}"
//! Variant  := Name [ "{" Field { "," Field } [","] "}" ]
//! Event    := "event" Name "from" Side ["unreliable"] { Attribute } Fields
//! Function := "function" Name "from" Side { Attribute } Fields "->" Fields
//! Side     := "Server" | "Client"
//! Fields   := "{" [Field { "," Field } [","]] "}"
//! Field    := Name ":" Type { Attribute }
//! Attribute := "@" Name [ "(" Number { "," Number } ")" ]
//! Type     := Base { "?" | "[" [Bounds] "]" }
//! Base     := "bool" | "u"N | "i"N | "int" "(" Number ".." Number ")" | "f32" | "f64"
//!           | "float" "(" Number ".." Number "," Number ")"
//!           | "vector" ["(" Number ".." Number "," Number ")"] | "rotation" "(" Number ")"
//!           | "unit" "(" Number ")"
//!           | "cframe" "(" Number ".." Number "," Number "," Number ")"
//!           | ("string" | "ascii" | "buffer") ["(" Bounds ")"] | "Instance" ["(" ClassName ")"] | "Handle"
//!           | "map" "(" Type "," Type ["," Bounds] ")" | EnumName | StructName | UnionName
//! Bounds   := Number | ".." Number | Number ".." Number
//! ```
//!
//! A `Name` may also be a keyword (`Token::word`); `names` holds the names that are refused.

use std::borrow::Cow;
use std::collections::HashMap;

use super::attribute::{AttributeName, AttributePlace};
use super::built_in_type::{BuiltInType, SizedInt};
use super::checks::UnitChecks;
use super::keyword::{DeclarationKind, Keyword};
use super::lexer::{SpannedToken, Token, tokenize_file};
use super::names::{is_luau_keyword, is_reserved_declaration};
use super::types::{
    Bounds, CALL_ID, COLD_WEIGHT, DEFAULT_WEIGHT, Declaration, Enum, EnumId, Event, Field, Function, HOT_WEIGHT,
    ListForm, MAX_SIZE, MAX_SORTED_SPAN, MAX_WEIGHT, Role, Schema, Side, Struct, StructId, Type, TypeId, UNION_TAG,
    Union, UnionId, Variant, reply_event_name, result_union_name,
};
use super::{SchemaError, Span};
use crate::error::Error;

/// The result of one parsing step. The error carries where it was found.
type Parsed<T> = Result<T, (Span, SchemaError)>;

/// `min..max, step`: the range a float, vector or cframe holds and the step it is sent in.
struct QuantizedRange {
    min: f64,
    max: f64,
    step: f64,
}

/// An attribute as written: its name, where, and the numbers in its parentheses.
struct Attribute {
    name: AttributeName,
    span: Span,
    arguments: Vec<f64>,
}

/// Where a list of fields appears. Only an event's own fields may be views: a struct's,
/// union's or function's Luau type is the same for its sender and its receiver.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldsOf {
    Struct,
    Variant,
    Event,
    Function,
}

/// The state of parsing one unit: the tokens, the place reached, and what has been declared.
struct Parser<'s> {
    /// Every token of the unit, ending with one `End`.
    tokens: Vec<SpannedToken<'s>>,
    /// The index in `tokens` of the next token to read.
    position: usize,
    /// What has been parsed so far.
    schema: Schema<'s>,
    /// Each enum, struct and union of the unit with the id it gets when declared, found before
    /// parsing so a type can be named before its declaration.
    type_names: HashMap<&'s str, Declaration>,
    /// Every name declared so far, with where.
    declared_names: HashMap<Cow<'s, str>, Span>,
    /// The unit's file names, indexed by `Span::file`.
    file_names: Vec<String>,
    /// What the checks after parsing need, recorded as the unit is read.
    checks: UnitChecks,
}

/// What an event's or function's attributes say.
struct EventAttributes {
    weight: f64,
    /// Where `@delta` was written, if it was.
    delta: Option<Span>,
}

/// One file of a unit: its name, which error messages show, and its text.
#[derive(Debug, Clone, Copy)]
pub struct SourceFile<'s> {
    pub name: &'s str,
    pub text: &'s str,
}

impl<'s> SourceFile<'s> {
    pub const fn new(name: &'s str, text: &'s str) -> SourceFile<'s> {
        SourceFile { name, text }
    }
}

/// Parses one schema on its own. Its spans name file 0.
pub fn parse(source: &str) -> Result<Schema<'_>, Error> {
    parse_unit(&[SourceFile::new("", source)])
}

/// Parses a unit, its files read as one text in the order given. Spans name a file by its index
/// in `files`.
///
/// # Errors
///
/// The first mistake found, as `Error::Schema`.
pub fn parse_unit<'s>(files: &[SourceFile<'s>]) -> Result<Schema<'s>, Error> {
    let schema_error = |(span, error)| Error::Schema(span, error);
    let tokens = tokenize_unit(files).map_err(schema_error)?;
    let file_names = files.iter().map(|file| file.name.to_string()).collect();
    let mut parser = Parser::new(tokens, file_names);
    parser.parse_schema().map_err(schema_error)?;
    parser.checks.run(&parser.schema).map_err(schema_error)?;
    let mut schema = parser.schema;
    schema.desugar();
    Ok(schema)
}

/// The tokens of every file in order, with one `End` at the very end.
fn tokenize_unit<'s>(files: &[SourceFile<'s>]) -> Parsed<Vec<SpannedToken<'s>>> {
    let mut tokens = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let mut file_tokens = tokenize_file(file.text, index as u32)?;
        let is_last = index + 1 == files.len();
        if !is_last {
            file_tokens.pop();
        }
        tokens.extend(file_tokens);
    }
    // Only when there are no files at all.
    if tokens.is_empty() {
        tokens.push(SpannedToken { token: Token::End, span: Span { file: 0, line: 1, column: 1 }, length: 0 });
    }
    Ok(tokens)
}

/// Finds each enum, struct and union declared in `tokens`, and the id it will get, without
/// parsing. The ids count up per kind in the order of the declarations, as the parser gives
/// them. Where two share a name the first wins here, and the parser refuses the second.
fn declared_type_names<'s>(tokens: &[SpannedToken<'s>]) -> HashMap<&'s str, Declaration> {
    let mut names = HashMap::new();
    let mut depth = 0usize;
    let (mut enums, mut structs, mut unions) = (0, 0, 0);
    for (index, spanned) in tokens.iter().enumerate() {
        match spanned.token {
            Token::Symbol("{") => depth += 1,
            Token::Symbol("}") => depth = depth.saturating_sub(1),
            Token::Keyword(Keyword::Declaration(kind)) if depth == 0 => {
                // In `event union from Server {}`, "union" is the name being declared.
                let is_declared_name = index
                    .checked_sub(1)
                    .is_some_and(|before| matches!(tokens[before].token, Token::Keyword(Keyword::Declaration(_))));
                if is_declared_name {
                    continue;
                }
                let Some(name) = tokens.get(index + 1).and_then(|next| next.token.word()) else { continue };
                let declaration = match kind {
                    DeclarationKind::Enum => Declaration::Enum(EnumId(next_id(&mut enums))),
                    DeclarationKind::Struct => Declaration::Struct(StructId(next_id(&mut structs))),
                    DeclarationKind::Union => Declaration::Union(UnionId(next_id(&mut unions))),
                    DeclarationKind::Event | DeclarationKind::Function => continue,
                };
                names.entry(name).or_insert(declaration);
            }
            Token::Name(_) | Token::Keyword(_) | Token::Number(_) | Token::Symbol(_) | Token::End => {}
        }
    }
    names
}

/// Returns `count`, then adds one to it.
fn next_id(count: &mut u32) -> u32 {
    *count += 1;
    *count - 1
}

/// An error saying `wanted` was expected where `found` is.
fn expected<T>(found: SpannedToken, wanted: impl Into<String>) -> Parsed<T> {
    Err((found.span, SchemaError::Expected { expected: wanted.into(), found: found.token.describe() }))
}

/// The keywords quoted and joined as a choice, for an error: `"a", "b" or "c"`.
fn one_of(keywords: &[Keyword]) -> String {
    let quoted: Vec<String> = keywords.iter().map(|keyword| format!("\"{keyword}\"")).collect();
    match quoted.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// The largest whole number a Luau number holds exactly, 2^53. An int's ends lie within it, so
/// the span between them fits an `i64`.
const MAX_EXACT_INT: f64 = 9_007_199_254_740_992.0;

fn is_whole(number: f64) -> bool {
    number.fract() == 0.0
}

/// Whether values of this type can be told apart by `==` in Luau, as a map's keys and a
/// `@distinct` list's items are: a bool, a number, an enum or a string. A float qualifies although
/// NaN is not equal to itself: a reader refuses a NaN map key, which no table can hold
/// (`message::maps`), and a distinct list's repeat check passes a NaN item over (`message::sorted`,
/// `message::write`).
fn is_key_type(ty: &Type) -> bool {
    match ty {
        Type::Bool
        | Type::Int { .. }
        | Type::Float { .. }
        | Type::Real { .. }
        | Type::Enum(_)
        | Type::String(_)
        | Type::Ascii(_) => true,
        Type::Vector { .. }
        | Type::RealVector
        | Type::Rotation { .. }
        | Type::Unit { .. }
        | Type::CFrame { .. }
        | Type::Struct(_)
        | Type::Union(_)
        | Type::Optional(_)
        | Type::Array { .. }
        | Type::Map { .. }
        | Type::Buffer(_)
        | Type::Instance { .. }
        | Type::Handle => false,
    }
}

impl<'s> Parser<'s> {
    fn new(tokens: Vec<SpannedToken<'s>>, file_names: Vec<String>) -> Self {
        Parser {
            type_names: declared_type_names(&tokens),
            tokens,
            position: 0,
            schema: Schema::default(),
            declared_names: HashMap::new(),
            file_names,
            checks: UnitChecks::default(),
        }
    }

    /// The next token, without reading it.
    fn peek(&self) -> SpannedToken<'s> {
        self.tokens[self.position]
    }

    /// Reads the next token. It stays on the final `End`, so reading on keeps returning `End`.
    fn next(&mut self) -> SpannedToken<'s> {
        let token = self.peek();
        if self.position + 1 < self.tokens.len() {
            self.position += 1;
        }
        token
    }

    fn at(&self, symbol: &str) -> bool {
        matches!(self.peek().token, Token::Symbol(found) if found == symbol)
    }

    /// Reads `symbol` if it comes next, and says whether it did.
    fn eat(&mut self, symbol: &str) -> bool {
        let found = self.at(symbol);
        if found {
            self.next();
        }
        found
    }

    fn expect_symbol(&mut self, symbol: &'static str) -> Parsed<Span> {
        match self.next() {
            SpannedToken { token: Token::Symbol(found), span, .. } if found == symbol => Ok(span),
            other => expected(other, format!("\"{symbol}\"")),
        }
    }

    /// Reads a name, or a keyword as a name; `what` names it in the error if something else comes
    /// next.
    fn expect_name(&mut self, what: &'static str) -> Parsed<(&'s str, Span)> {
        let next = self.next();
        match next.token.word() {
            Some(name) => Ok((name, next.span)),
            None => expected(next, what),
        }
    }

    fn expect_number(&mut self) -> Parsed<f64> {
        match self.next() {
            SpannedToken { token: Token::Number(number), .. } => Ok(number),
            other => expected(other, "a number"),
        }
    }

    /// `{ item, item, ... }`, with an optional comma after the last item.
    fn braced_list(&mut self, mut item: impl FnMut(&mut Self) -> Parsed<()>) -> Parsed<()> {
        self.expect_symbol("{")?;
        while !self.at("}") {
            item(self)?;
            if !self.eat(",") && !self.at("}") {
                return expected(self.peek(), "\",\" or \"}\"");
            }
        }
        self.expect_symbol("}")?;
        Ok(())
    }

    /// Claims a name for a declaration. Types, events and functions share one set of names.
    fn declare(&mut self, name: Cow<'s, str>, span: Span) -> Parsed<()> {
        if is_reserved_declaration(&name) {
            return Err((span, SchemaError::ReservedName(name.into_owned())));
        }
        if let Some(first) = self.declared_names.get(&name) {
            let location = if first.file == span.file {
                format!("line {}", first.line)
            } else {
                format!("line {} of {}", first.line, self.file_names[first.file as usize])
            };
            return Err((span, SchemaError::AlreadyDeclared { name: name.into_owned(), at: location }));
        }
        self.declared_names.insert(name, span);
        Ok(())
    }

    /// The declarations of the whole unit, up to its `End`.
    fn parse_schema(&mut self) -> Parsed<()> {
        loop {
            let kind = match self.next() {
                SpannedToken { token: Token::End, .. } => return Ok(()),
                SpannedToken { token: Token::Keyword(Keyword::Declaration(kind)), .. } => kind,
                other => return expected(other, one_of(&DeclarationKind::ALL.map(DeclarationKind::keyword))),
            };
            match kind {
                DeclarationKind::Enum => self.enum_declaration()?,
                DeclarationKind::Struct => self.struct_declaration()?,
                DeclarationKind::Union => self.union_declaration()?,
                DeclarationKind::Event => self.event_declaration()?,
                DeclarationKind::Function => self.function_declaration()?,
            }
        }
    }

    fn enum_declaration(&mut self) -> Parsed<()> {
        let (name, span) = self.expect_name("an enum name")?;
        let id = EnumId(self.schema.enums.len() as u32);
        self.declare(Cow::Borrowed(name), span)?;
        let mut values: Vec<Cow<'s, str>> = Vec::new();
        self.braced_list(|parser| {
            let (value, span) = parser.expect_name("an enum value")?;
            if values.iter().any(|existing| existing == value) {
                return Err((span, SchemaError::Repeated { kind: "enum value", name: value.to_string() }));
            }
            values.push(Cow::Borrowed(value));
            Ok(())
        })?;
        if values.is_empty() {
            return Err((span, SchemaError::EmptyEnum));
        }
        self.schema.enums.push(Enum { name: Cow::Borrowed(name), values });
        self.schema.declarations.push(Declaration::Enum(id));
        Ok(())
    }

    fn struct_declaration(&mut self) -> Parsed<()> {
        let (name, span) = self.expect_name("a struct name")?;
        let id = StructId(self.schema.structs.len() as u32);
        self.declare(Cow::Borrowed(name), span)?;
        let fields = self.fields(FieldsOf::Struct)?;
        if fields.is_empty() {
            return Err((span, SchemaError::EmptyStruct));
        }
        self.schema.structs.push(Struct { name: Cow::Borrowed(name), fields });
        self.schema.declarations.push(Declaration::Struct(id));
        self.checks.declared(Declaration::Struct(id), span);
        Ok(())
    }

    fn union_declaration(&mut self) -> Parsed<()> {
        let (name, span) = self.expect_name("a union name")?;
        let id = UnionId(self.schema.unions.len() as u32);
        self.declare(Cow::Borrowed(name), span)?;
        let mut variants: Vec<Variant<'s>> = Vec::new();
        self.braced_list(|parser| {
            let (variant, span) = parser.expect_name("a variant name")?;
            if variants.iter().any(|existing| existing.name == variant) {
                return Err((span, SchemaError::Repeated { kind: "variant", name: variant.to_string() }));
            }
            let fields = if parser.at("{") { parser.fields(FieldsOf::Variant)? } else { Vec::new() };
            if fields.iter().any(|field| field.name == UNION_TAG) {
                return Err((span, SchemaError::VariantTag));
            }
            variants.push(Variant { name: Cow::Borrowed(variant), fields });
            Ok(())
        })?;
        if variants.is_empty() {
            return Err((span, SchemaError::EmptyUnion));
        }
        self.schema.unions.push(Union { name: Cow::Borrowed(name), variants });
        self.schema.declarations.push(Declaration::Union(id));
        self.checks.declared(Declaration::Union(id), span);
        Ok(())
    }

    fn event_declaration(&mut self) -> Parsed<()> {
        let (name, span) = self.expect_name("an event name")?;
        self.declare(Cow::Borrowed(name), span)?;
        let index = self.schema.events.len();
        let from = self.sending_side()?;
        let reliable = self.peek().token != Token::Keyword(Keyword::Unreliable);
        if !reliable {
            self.next();
            self.checks.unreliable_event(index, span);
        }
        let EventAttributes { weight, delta } = self.event_attributes()?;
        if let Some(delta) = delta
            && !reliable
        {
            return Err((delta, SchemaError::DeltaUnreliable));
        }
        let fields = self.fields(FieldsOf::Event)?;
        self.schema.events.push(Event {
            name: Cow::Borrowed(name),
            from,
            reliable,
            role: Role::Message,
            fields,
            weight,
            delta: delta.is_some(),
        });
        if let Some(span) = delta {
            self.checks.delta_event(index, span);
        }
        Ok(())
    }

    /// Declares the function's own name and the names `Schema::desugar` will give its reply
    /// event and result union, so none of them clashes with another declaration.
    fn function_declaration(&mut self) -> Parsed<()> {
        let (name, span) = self.expect_name("a function name")?;
        self.declare(Cow::Borrowed(name), span)?;
        self.declare(Cow::Owned(reply_event_name(name)), span)?;
        self.declare(Cow::Owned(result_union_name(name)), span)?;
        let from = self.sending_side()?;
        let EventAttributes { weight, delta } = self.event_attributes()?;
        if let Some(delta) = delta {
            return Err((delta, SchemaError::DeltaFunction));
        }
        let arguments = self.fields(FieldsOf::Function)?;
        self.expect_symbol("->")?;
        let results = self.fields(FieldsOf::Function)?;
        // A field named `CallId` would clash with the call id that `desugar` adds to the request and
        // reply, and a result named `Kind` with the union tag of the result union's `Ok` variant.
        if arguments.iter().chain(&results).any(|field| field.name == CALL_ID) {
            return Err((span, SchemaError::CallIdField));
        }
        if results.iter().any(|field| field.name == UNION_TAG) {
            return Err((span, SchemaError::ResultTag));
        }
        self.schema.functions.push(Function { name: Cow::Borrowed(name), from, weight, arguments, results });
        Ok(())
    }

    /// What an event's or function's attributes say: its weight, from at most one of `@hot`,
    /// `@cold` and `@weight(N)`, and where `@delta` is written, if it is.
    fn event_attributes(&mut self) -> Parsed<EventAttributes> {
        let mut found = EventAttributes { weight: DEFAULT_WEIGHT, delta: None };
        let mut weighed = false;
        for attribute in self.attributes(AttributePlace::Event)? {
            let weight = match attribute.name {
                AttributeName::Delta => {
                    found.delta = Some(attribute.span);
                    continue;
                }
                AttributeName::Hot => HOT_WEIGHT,
                AttributeName::Cold => COLD_WEIGHT,
                AttributeName::Weight => {
                    let weight = attribute.arguments[0];
                    if !(weight > 0.0 && weight <= MAX_WEIGHT) {
                        return Err((attribute.span, SchemaError::Weight(weight)));
                    }
                    weight
                }
                AttributeName::Sorted | AttributeName::Distinct | AttributeName::Soa | AttributeName::View => {
                    unreachable!("only an event's attributes are read here")
                }
            };
            if weighed {
                return Err((attribute.span, SchemaError::WeightTwice));
            }
            weighed = true;
            found.weight = weight;
        }
        Ok(found)
    }

    /// `"from" Side`.
    fn sending_side(&mut self) -> Parsed<Side> {
        match self.next() {
            SpannedToken { token: Token::Keyword(Keyword::From), .. } => {}
            other => return expected(other, format!("\"{}\"", Keyword::From)),
        }
        match self.next() {
            SpannedToken { token: Token::Keyword(Keyword::Side(side)), .. } => Ok(side),
            other => expected(other, one_of(&Side::BOTH.map(Keyword::Side))),
        }
    }

    /// `{ Name: Type, ... }`, which may be empty.
    fn fields(&mut self, of: FieldsOf) -> Parsed<Vec<Field<'s>>> {
        let mut fields: Vec<Field<'s>> = Vec::new();
        self.braced_list(|parser| {
            let (name, span) = parser.expect_name("a field name")?;
            if fields.iter().any(|field| field.name == name) {
                return Err((span, SchemaError::Repeated { kind: "field", name: name.to_string() }));
            }
            if is_luau_keyword(name) {
                return Err((span, SchemaError::KeywordField(name.to_string())));
            }
            parser.expect_symbol(":")?;
            let ty = parser.ty()?;
            let attributes = parser.attributes(AttributePlace::Field)?;
            let view = attributes.iter().find(|attribute| attribute.name == AttributeName::View);
            if let Some(view) = view
                && of != FieldsOf::Event
            {
                return Err((view.span, SchemaError::ViewPlace));
            }
            let ty = parser.field_attributes(ty, &attributes)?;
            fields.push(Field { name: Cow::Borrowed(name), ty });
            Ok(())
        })?;
        Ok(fields)
    }

    /// The attributes written next, each one that may be written at `place`, once, with as many
    /// numbers as it takes.
    fn attributes(&mut self, place: AttributePlace) -> Parsed<Vec<Attribute>> {
        let mut attributes: Vec<Attribute> = Vec::new();
        while self.at("@") {
            let span = self.next().span;
            let (text, _) = self.expect_name("an attribute name")?;
            let name = match AttributeName::from_text(text) {
                Some(name) if name.place() == place => name,
                _ => return Err((span, SchemaError::UnknownAttribute { name: text.to_string(), place })),
            };
            if attributes.iter().any(|attribute| attribute.name == name) {
                return Err((span, SchemaError::Repeated { kind: "attribute", name: format!("@{name}") }));
            }
            let mut arguments = Vec::new();
            if self.eat("(") {
                loop {
                    arguments.push(self.expect_number()?);
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect_symbol(")")?;
            }
            if arguments.len() != name.arguments() {
                return Err((span, SchemaError::AttributeArguments { name: name.text(), expected: name.arguments() }));
            }
            attributes.push(Attribute { name, span, arguments });
        }
        Ok(attributes)
    }

    /// A field's type with its attributes applied. `@sorted`, `@distinct`, `@soa` and `@view`
    /// are facts about the field's list, or the list inside its optional.
    fn field_attributes(&mut self, ty: TypeId, attributes: &[Attribute]) -> Parsed<TypeId> {
        let Some(first) = attributes.first() else { return Ok(ty) };
        let (list, optional) = match *self.schema.ty(ty) {
            Type::Optional(inner) => (inner, true),
            _ => (ty, false),
        };
        let Type::Array { element, bounds, mut form } = *self.schema.ty(list) else {
            return Err((first.span, SchemaError::ListAttribute(first.name.text())));
        };
        for attribute in attributes {
            debug_assert!(attribute.arguments.is_empty(), "a field's attributes take no numbers");
            match attribute.name {
                AttributeName::Delta | AttributeName::Hot | AttributeName::Cold | AttributeName::Weight => {
                    unreachable!("only a field's attributes are read here")
                }
                AttributeName::Sorted => {
                    let fits =
                        matches!(*self.schema.ty(element), Type::Int { min, max, .. } if max - min <= MAX_SORTED_SPAN);
                    if !fits {
                        return Err((attribute.span, SchemaError::SortedElements));
                    }
                    form.sorted = true;
                }
                AttributeName::Distinct => {
                    if !is_key_type(self.schema.ty(element)) {
                        return Err((attribute.span, SchemaError::DistinctElements));
                    }
                    form.distinct = true;
                }
                AttributeName::Soa => {
                    let Type::Struct(id) = *self.schema.ty(element) else {
                        return Err((attribute.span, SchemaError::ColumnElements));
                    };
                    self.checks.column_struct(id, attribute.span);
                    form.columns = true;
                }
                AttributeName::View => form.view = true,
            }
        }
        if form.view && (form.sorted || form.distinct || form.columns) {
            let view = attributes.iter().find(|attribute| attribute.name == AttributeName::View);
            return Err((view.map_or(first.span, |view| view.span), SchemaError::ViewWith));
        }
        let list = self.schema.intern(Type::Array { element, bounds, form });
        Ok(if optional { self.schema.intern(Type::Optional(list)) } else { list })
    }

    /// A base type and its `?` and `[Bounds]` suffixes, applied left to right, interned.
    fn ty(&mut self) -> Parsed<TypeId> {
        let base = self.base_type()?;
        let mut ty = self.schema.intern(base);
        loop {
            let span = self.peek().span;
            let is_optional = matches!(self.schema.ty(ty), Type::Optional(_));
            if self.eat("?") {
                if is_optional {
                    return Err((span, SchemaError::OptionalTwice));
                }
                ty = self.schema.intern(Type::Optional(ty));
            } else if self.eat("[") {
                if is_optional {
                    return Err((span, SchemaError::OptionalElements));
                }
                let bounds = self.bounds("]")?;
                self.expect_symbol("]")?;
                ty = self.schema.intern(Type::Array { element: ty, bounds, form: ListForm::default() });
            } else {
                return Ok(ty);
            }
        }
    }

    /// A type without its suffixes: `Base` in the grammar.
    fn base_type(&mut self) -> Parsed<Type<'s>> {
        let (name, span) = self.expect_name("a type")?;
        let Some(built_in) = BuiltInType::from_text(name) else { return self.named_type(name, span) };
        let ty = match built_in {
            BuiltInType::Bool => Type::Bool,
            BuiltInType::F32 => Type::Real { wide: false },
            BuiltInType::F64 => Type::Real { wide: true },
            BuiltInType::Handle => Type::Handle,
            BuiltInType::Int => self.int_type(span)?,
            BuiltInType::Float => {
                let QuantizedRange { min, max, step } = self.parenthesized_quantized_range(BuiltInType::Float, span)?;
                Type::Float { min, max, step }
            }
            BuiltInType::Vector if self.at("(") => {
                let QuantizedRange { min, max, step } =
                    self.parenthesized_quantized_range(BuiltInType::Vector, span)?;
                Type::Vector { min, max, step }
            }
            BuiltInType::Vector => Type::RealVector,
            BuiltInType::Rotation => Type::Rotation { degrees: self.parenthesized_degrees(span)? },
            BuiltInType::Unit => Type::Unit { degrees: self.parenthesized_degrees(span)? },
            BuiltInType::CFrame => self.cframe_type(span)?,
            BuiltInType::String => Type::String(self.optional_size()?),
            BuiltInType::Ascii => Type::Ascii(self.optional_size()?),
            BuiltInType::Buffer => Type::Buffer(self.optional_size()?),
            BuiltInType::Instance => self.instance_type()?,
            BuiltInType::Map => self.map_type(span)?,
        };
        Ok(ty)
    }

    /// `(min..max)`, after `int`.
    fn int_type(&mut self, span: Span) -> Parsed<Type<'s>> {
        self.expect_symbol("(")?;
        let min = self.expect_number()?;
        self.expect_symbol("..")?;
        let max = self.expect_number()?;
        self.expect_symbol(")")?;
        let exact = |end: f64| is_whole(end) && end.abs() <= MAX_EXACT_INT;
        if !exact(min) || !exact(max) || min >= max {
            return Err((span, SchemaError::IntRange { min, max }));
        }
        Ok(Type::Int { min: min as i64, max: max as i64, wraps: false })
    }

    /// `min..max, step`. `kind` names the type in the error.
    fn quantized_range(&mut self, kind: BuiltInType, span: Span) -> Parsed<QuantizedRange> {
        let min = self.expect_number()?;
        self.expect_symbol("..")?;
        let max = self.expect_number()?;
        self.expect_symbol(",")?;
        let step = self.expect_number()?;
        // A step wider than `max - min` leaves no value above `min` that is within `max`.
        if !(min.is_finite() && max.is_finite() && min < max && step > 0.0 && step <= max - min) {
            return Err((span, SchemaError::QuantizedRange { kind: kind.text(), min, max, step }));
        }
        Ok(QuantizedRange { min, max, step })
    }

    /// `(min..max, step)`, after `float` or `vector`.
    fn parenthesized_quantized_range(&mut self, kind: BuiltInType, span: Span) -> Parsed<QuantizedRange> {
        self.expect_symbol("(")?;
        let range = self.quantized_range(kind, span)?;
        self.expect_symbol(")")?;
        Ok(range)
    }

    /// Reads the largest error, in degrees, a rotation or unit vector may be sent with.
    fn error_degrees(&mut self, span: Span) -> Parsed<f64> {
        let degrees = self.expect_number()?;
        if !(0.001..=45.0).contains(&degrees) {
            return Err((span, SchemaError::Degrees(degrees)));
        }
        Ok(degrees)
    }

    /// `(degrees)`, after `rotation` or `unit`.
    fn parenthesized_degrees(&mut self, span: Span) -> Parsed<f64> {
        self.expect_symbol("(")?;
        let degrees = self.error_degrees(span)?;
        self.expect_symbol(")")?;
        Ok(degrees)
    }

    /// `(min..max, step, degrees)`, after `cframe`.
    fn cframe_type(&mut self, span: Span) -> Parsed<Type<'s>> {
        self.expect_symbol("(")?;
        let QuantizedRange { min, max, step } = self.quantized_range(BuiltInType::CFrame, span)?;
        self.expect_symbol(",")?;
        let degrees = self.error_degrees(span)?;
        self.expect_symbol(")")?;
        Ok(Type::CFrame { min, max, step, degrees })
    }

    /// `Bounds`, or no bounds at all when `closing` comes next. `..max` means `0..max`, and a
    /// lone number is an exact count.
    fn bounds(&mut self, closing: &str) -> Parsed<Bounds> {
        let span = self.peek().span;
        if self.at(closing) {
            return Ok(Bounds::UNBOUNDED);
        }
        let (min, max) = if self.eat("..") {
            (0.0, self.expect_number()?)
        } else {
            let first = self.expect_number()?;
            if self.eat("..") { (first, self.expect_number()?) } else { (first, first) }
        };
        if !is_whole(min) || !is_whole(max) || min < 0.0 || min > max || max > f64::from(MAX_SIZE) {
            return Err((span, SchemaError::Size { min, max }));
        }
        Ok(Bounds { min: min as u32, max: Some(max as u32) })
    }

    /// The `(Bounds)` that may follow `string`, `ascii` or `buffer`.
    fn optional_size(&mut self) -> Parsed<Bounds> {
        if !self.eat("(") {
            return Ok(Bounds::UNBOUNDED);
        }
        let bounds = self.bounds(")")?;
        self.expect_symbol(")")?;
        Ok(bounds)
    }

    /// The `(ClassName)` that may follow `Instance`.
    fn instance_type(&mut self) -> Parsed<Type<'s>> {
        if !self.eat("(") {
            return Ok(Type::Instance { class: None });
        }
        let (class, _) = self.expect_name("a class name")?;
        self.expect_symbol(")")?;
        Ok(Type::Instance { class: Some(Cow::Borrowed(class)) })
    }

    /// `(Key, Value[, Bounds])`, after `map`.
    fn map_type(&mut self, span: Span) -> Parsed<Type<'s>> {
        self.expect_symbol("(")?;
        let key = self.ty()?;
        if !is_key_type(self.schema.ty(key)) {
            return Err((span, SchemaError::MapKey));
        }
        self.expect_symbol(",")?;
        let value = self.ty()?;
        if matches!(self.schema.ty(value), Type::Optional(_)) {
            return Err((span, SchemaError::OptionalMapValues));
        }
        let bounds = if self.eat(",") { self.bounds(")")? } else { Bounds::UNBOUNDED };
        self.expect_symbol(")")?;
        Ok(Type::Map { key, value, bounds })
    }

    /// A sized integer such as `u8` or `i32`, or a declared enum, struct or union.
    fn named_type(&self, name: &str, span: Span) -> Parsed<Type<'s>> {
        if let Some(sized) = SizedInt::parse(name) {
            return sized.to_type().map_err(|error| (span, error));
        }
        match self.type_names.get(name) {
            Some(Declaration::Enum(id)) => Ok(Type::Enum(*id)),
            Some(Declaration::Struct(id)) => Ok(Type::Struct(*id)),
            Some(Declaration::Union(id)) => Ok(Type::Union(*id)),
            None => Err((span, SchemaError::UnknownType(name.to_string()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(source: &str) -> SchemaError {
        match parse(source) {
            Err(Error::Schema(_, error)) => error,
            other => panic!("expected a schema error, got {other:?}"),
        }
    }

    #[test]
    fn ints_past_what_luau_holds_exactly_are_refused() {
        let wide = "event E from Server { X: int(-9000000000000000000..9000000000000000000) }";
        assert!(matches!(error(wide), SchemaError::IntRange { .. }));
        let sorted = "event E from Server { X: int(-9000000000000000000..9000000000000000000)[] @sorted }";
        assert!(matches!(error(sorted), SchemaError::IntRange { .. }));
        assert!(parse("event E from Server { X: int(-9007199254740992..-9007199254740000) }").is_ok());
    }

    #[test]
    fn built_in_type_names_cannot_be_declared() {
        for source in ["enum bool { Yes, No }", "struct u8 { A: bool }", "union int { A }", "struct unit { A: u8 }"] {
            assert!(matches!(error(source), SchemaError::ReservedName(_)), "{source}");
        }
    }

    #[test]
    fn attributes_are_refused_where_their_facts_cannot_hold() {
        let cases = [
            ("event E from Client { A: string[] @sorted }", "sorted"),
            (
                "struct S { X: u8 }
event E from Client { A: S[] @distinct }",
                "distinct",
            ),
            ("event E from Client { A: u8[] @soa }", "soa"),
            (
                "event E from Client { A: S[] @soa }
struct S { X: u8? }",
                "soa",
            ),
            ("event E from Client { A: u8 @sorted }", "list"),
            ("struct S { A: u8[] @view }", "view place"),
            ("function F from Client { A: u8[] @view } -> { B: u8 }", "view place"),
            ("event E from Client { A: u8[] @sorted @view }", "view with"),
            ("event E from Client { A: u8[] @hot }", "unknown"),
            ("event E from Client { A: u8[] @sorted @sorted }", "repeated"),
            ("event E from Client @hot @cold { A: u8 }", "twice"),
            ("event E from Client @weight(0) { A: u8 }", "weight"),
            ("event E from Client @weight { A: u8 }", "arguments"),
            ("event E from Client unreliable @delta { A: u8 }", "delta unreliable"),
            ("function F from Client @delta { A: u8 } -> { B: u8 }", "delta function"),
            (
                "event E from Client @delta { A: bool, B: S, C: u8[] @sorted, D: S[] }
struct S { X: u8 }",
                "delta fields",
            ),
        ];
        for (source, kind) in cases {
            let error = error(source);
            let expected = match kind {
                "sorted" => matches!(error, SchemaError::SortedElements),
                "distinct" => matches!(error, SchemaError::DistinctElements),
                "soa" => matches!(error, SchemaError::ColumnElements),
                "list" => matches!(error, SchemaError::ListAttribute(_)),
                "view place" => matches!(error, SchemaError::ViewPlace),
                "view with" => matches!(error, SchemaError::ViewWith),
                "unknown" => matches!(error, SchemaError::UnknownAttribute { .. }),
                "repeated" => matches!(error, SchemaError::Repeated { .. }),
                "twice" => matches!(error, SchemaError::WeightTwice),
                "weight" => matches!(error, SchemaError::Weight(_)),
                "delta unreliable" => matches!(error, SchemaError::DeltaUnreliable),
                "delta function" => matches!(error, SchemaError::DeltaFunction),
                "delta fields" => matches!(error, SchemaError::DeltaFields),
                _ => matches!(error, SchemaError::AttributeArguments { .. }),
            };
            assert!(expected, "{source}: {error:?}");
        }
        let schema = parse(
            "event E from Client { A: S[..4]? @soa }
struct S { X: u8, Y: T }
struct T { Z: u8? }",
        )
        .expect("a struct declared later, holding an optional only within a field's struct");
        let Type::Optional(list) = *schema.ty(schema.events[0].fields[0].ty) else { panic!("an optional list") };
        assert!(matches!(schema.ty(list), Type::Array { form: ListForm { columns: true, .. }, .. }));
        let schema = parse("event E from Server @cold @delta { A: bool? }").expect("an optional bool is kept");
        assert!(schema.events[0].delta && schema.events[0].weight == COLD_WEIGHT);
    }

    #[test]
    fn functions_become_a_request_and_a_reply() {
        let schema = parse("function Buy from Client { Item: u16 } -> { Granted: bool }").expect("valid schema");
        let names: Vec<&str> = schema.events.iter().map(|event| event.name.as_ref()).collect();
        assert_eq!(names, ["Buy", "BuyReply"]);
        assert_eq!(schema.events[0].fields[0].name, "CallId");
        assert_eq!(schema.events[1].from, Side::Server);
        assert_eq!(schema.unions[0].name, "BuyResult");
    }

    #[test]
    fn a_unit_reads_its_files_as_one() {
        let files = [
            SourceFile::new("A.courier", "event Hit from Server { W: Weapon, S: Spot }"),
            SourceFile::new("B.courier", "struct Spot { X: u8 }"),
        ];
        let schema = parse_unit(&files).map(|schema| schema.structs.len());
        assert!(matches!(schema, Err(Error::Schema(Span { file: 0, .. }, SchemaError::UnknownType(_)))));
        let files = [
            SourceFile::new("A.courier", "event Hit from Server { W: Weapon, S: Spot }"),
            SourceFile::new("B.courier", "struct Spot { X: u8 }\nenum Weapon { Sword, Bow }"),
        ];
        let schema = parse_unit(&files).expect("valid unit");
        assert_eq!((schema.enums[0].name.as_ref(), schema.structs[0].name.as_ref()), ("Weapon", "Spot"));
        let files = [
            SourceFile::new("A.courier", "event Hit from Server {}"),
            SourceFile::new("B.courier", "\nevent Hit from Client {}"),
        ];
        let Err(Error::Schema(span, SchemaError::AlreadyDeclared { at, .. })) = parse_unit(&files) else {
            panic!("a repeated name")
        };
        assert_eq!((span.file, span.line, at.as_str()), (1, 2, "line 1 of A.courier"));
    }

    #[test]
    fn types_may_be_used_before_they_are_declared() {
        let schema = parse("event A from Server { P: Pair } struct Pair { L: Side, R: Side } enum Side { L, R }")
            .expect("valid schema");
        assert_eq!(schema.structs[0].name, "Pair");
        assert!(matches!(error("struct A { B: B? } struct B { A: A[] }"), SchemaError::HoldsItself(_)));
        let unreliable = "event E from Server unreliable { P: P } struct P { I: Instance }";
        assert!(matches!(error(unreliable), SchemaError::UnreliableInstances(_)));
    }

    #[test]
    fn maps_and_full_precision_floats_parse() {
        let schema = parse("event A from Server { M: map(string(..50), u8, ..500), F: f32, D: f64, V: vector }")
            .expect("valid schema");
        let fields = &schema.events[0].fields;
        let Type::Map { bounds, .. } = schema.ty(fields[0].ty) else { panic!("a map") };
        assert_eq!(bounds.max, Some(500));
        assert_eq!(schema.ty(fields[1].ty), &Type::Real { wide: false });
        assert_eq!(schema.ty(fields[2].ty), &Type::Real { wide: true });
        assert_eq!(schema.ty(fields[3].ty), &Type::RealVector);
    }

    #[test]
    fn types_are_shared_in_the_arena() {
        let schema = parse("event A from Server { X: u8, Y: u8, Z: u8? }").expect("valid schema");
        let fields = &schema.events[0].fields;
        assert_eq!(fields[0].ty, fields[1].ty);
        assert_eq!(schema.ty(fields[2].ty), &Type::Optional(fields[0].ty));
    }

    #[test]
    fn mistakes_name_their_kind() {
        assert!(matches!(error("event A from Server { X: u33 }"), SchemaError::IntWidth(33)));
        assert!(matches!(error("event A from Server { X: Thing }"), SchemaError::UnknownType(_)));
        assert!(matches!(error("event A from Server { X: u8?[] }"), SchemaError::OptionalElements));
        assert!(matches!(error("struct S { A: u8 } event A from Server { X: map(S, u8) }"), SchemaError::MapKey));
        assert!(matches!(error("event A from Server { X: map(u8, u8?) }"), SchemaError::OptionalMapValues));
        assert!(matches!(error("event A from Server { end: u8 }"), SchemaError::KeywordField(_)));
        assert!(matches!(error("enum E {}"), SchemaError::EmptyEnum));
        assert!(matches!(error("union U {}"), SchemaError::EmptyUnion));
        assert!(matches!(error("struct S { A: S }"), SchemaError::HoldsItself(_)));
        assert!(matches!(error("union U { A { B: U[] }, C }"), SchemaError::HoldsItself(_)));
        assert!(matches!(error("event A from Server {} event A from Client {}"), SchemaError::AlreadyDeclared { .. }));
        assert!(matches!(error("event A from Elsewhere {}"), SchemaError::Expected { .. }));
        assert!(matches!(error("event A from Server unreliable { P: Instance }"), SchemaError::UnreliableInstances(_)));
        assert!(matches!(error("event A from Server unreliable { P: Handle[] }"), SchemaError::UnreliableInstances(_)));
        assert!(matches!(error("function F from Client { CallId: u8 } -> {}"), SchemaError::CallIdField));
        assert!(matches!(error("function F from Client {} -> { CallId: u8 }"), SchemaError::CallIdField));
        assert!(matches!(error("function F from Client {} -> { Kind: u8 }"), SchemaError::ResultTag));
        assert!(matches!(error("event A from Server { X: float(0..1, 2) }"), SchemaError::QuantizedRange { .. }));
        let endless = format!("event A from Server {{ X: float(0..1{}, 1) }}", "0".repeat(310));
        assert!(matches!(error(&endless), SchemaError::QuantizedRange { .. }));
    }
}
