//! The names the module makes up itself: the symbols, such as the writer `WriteHit` or the
//! table `Weapon_NAMES`, and the locals that hold a message's fields. Each is printed as it is
//! spelled, unless something else the module uses already has that name: a runtime function,
//! a fixed local, a temporary, a Luau library, or an earlier symbol spelled alike. Then it
//! takes the first free `Name_1`, `Name_2` and so on, so a name made from a schema's names can
//! never hide what the generated code calls.
//!
//! Symbols are settled first, in the order they were made, so a field local also stays clear
//! of every symbol. Other names are collected from everything the module prints except type
//! text, and from every identifier in its verbatim templates, so a template's names never need
//! listing by hand. One walk finds the fields, from the parameters and locals that declare
//! them, and every other name is only compared with the module's own.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::ast::{Arena, Branch, Declaration, Expr, Name, Stmt, TypedName};

/// How the module's own names are printed, where that is not as they are spelled.
pub struct OwnNames<'a> {
    fields: HashMap<&'a str, String>,
    /// By symbol id.
    symbols: HashMap<u32, String>,
}

/// The letter and number of a name shaped like a temporary, as `S12` is.
fn temp_shape(name: &str) -> Option<(char, u32)> {
    let mut characters = name.chars();
    let letter = characters.next()?;
    let digits = characters.as_str();
    if !letter.is_ascii_uppercase() || digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // `S012` prints differently from the temporary `S12`.
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    Some((letter, digits.parse().ok()?))
}

/// The names other than the module's own that one of them could meet: its own spelling, or
/// one of the numbered names it could move to.
struct Taken<'o> {
    own: &'o HashSet<&'o str>,
    /// For each first byte, the lengths an own name or one of its numbered names can have:
    /// most names fail this, and are passed by. A length of 63 or more shares one bit.
    lengths: [u64; 256],
    /// The own names shaped like a temporary, such as `S12`, as its letter and number.
    temp_shaped: HashSet<(char, u32)>,
    names: HashSet<String>,
}

impl<'o> Taken<'o> {
    fn new(own: &'o HashSet<&'o str>) -> Taken<'o> {
        let mut lengths = [0u64; 256];
        for name in own {
            let Some(&first) = name.as_bytes().first() else { continue };
            // Its own length, and every length from two more on, for `_1`, `_12`, ...
            let length = name.len().min(63);
            let numbered = if length + 2 < 64 { u64::MAX << (length + 2) } else { 1 << 63 };
            lengths[usize::from(first)] |= (1 << length) | numbered;
        }
        let temp_shaped = own.iter().filter_map(|name| temp_shape(name)).collect();
        Taken { own, lengths, temp_shaped, names: HashSet::new() }
    }

    /// Notes `name` unless it is one of the module's own, which are settled among themselves.
    fn note_name(&mut self, name: &Name) {
        match *name {
            Name::Field(_) | Name::Symbol(_) => {}
            // `buffer.readu32` takes the name `buffer`.
            Name::Fixed(text) => self.note(text.split('.').next().unwrap_or(text)),
            Name::Temp(letter, number) => self.note_temp(letter, number),
        }
    }

    /// Notes `name` if it is an own name or one of their numbered names.
    fn note(&mut self, name: &str) {
        let Some(&first) = name.as_bytes().first() else { return };
        if self.lengths[usize::from(first)] & (1 << name.len().min(63)) == 0 {
            return;
        }
        if self.own.contains(name) || self.is_numbered_own(name) {
            self.names.insert(name.to_string());
        }
    }

    /// A temporary such as `S12` matters only when an own name has that shape, which is rare.
    fn note_temp(&mut self, letter: char, number: u32) {
        if !self.temp_shaped.is_empty() && self.temp_shaped.contains(&(letter, number)) {
            self.names.insert(format!("{letter}{number}"));
        }
    }

    /// `Name_2`, for an own name `Name`.
    fn is_numbered_own(&self, name: &str) -> bool {
        let Some((own, number)) = name.rsplit_once('_') else { return false };
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) && self.own.contains(own)
    }
}

/// What the walk over a module's statements finds.
enum Found<'p, 'a> {
    /// A name declared outside the templates: a parameter, local, loop variable or function.
    Declared(Name<'a>),
    /// The text of a verbatim template.
    Template(&'p str),
}

/// Finds the names of a function's parameters.
fn parameter_names<'p, 'a>(parameters: &[TypedName<'a>], each: &mut impl FnMut(Found<'p, 'a>)) {
    for TypedName { name, .. } in parameters {
        each(Found::Declared(*name));
    }
}

/// What `block` finds, in it and in the blocks inside it.
fn statements<'p, 'a>(block: &'p [Stmt<'a>], each: &mut impl FnMut(Found<'p, 'a>)) {
    for stmt in block {
        match stmt {
            Stmt::Local { name, .. } => each(Found::Declared(*name)),
            Stmt::Locals { names, .. } => {
                for name in names {
                    each(Found::Declared(*name));
                }
            }
            Stmt::Declare(declared) => {
                for Declaration { name, .. } in declared {
                    each(Found::Declared(*name));
                }
            }
            Stmt::For { variable: name, from: _, to: _, body } => {
                each(Found::Declared(*name));
                statements(body, each);
            }
            Stmt::ForIn { names, values: _, body } => {
                for name in names {
                    each(Found::Declared(*name));
                }
                statements(body, each);
            }
            Stmt::Function { name, function } => {
                each(Found::Declared(*name));
                parameter_names(&function.parameters, each);
                statements(&function.body, each);
            }
            Stmt::If { branches, otherwise } => {
                for Branch { body, .. } in branches {
                    statements(body, each);
                }
                if let Some(body) = otherwise {
                    statements(body, each);
                }
            }
            Stmt::While { body, .. } | Stmt::Do(body) => statements(body, each),
            Stmt::Verbatim(text) => each(Found::Template(text)),
            Stmt::Assign(..)
            | Stmt::Compound(..)
            | Stmt::Call { .. }
            | Stmt::Return(_)
            | Stmt::Break
            | Stmt::TypeAlias { .. }
            | Stmt::Blank
            | Stmt::Slot(_) => {}
        }
    }
}

/// Calls `each` for every declared name and template in the arena's function expressions and in
/// `block`.
fn walk<'p, 'a>(arena: &'p Arena<'a>, block: &'p [Stmt<'a>], each: &mut impl FnMut(Found<'p, 'a>)) {
    for function in &arena.functions {
        parameter_names(&function.parameters, each);
        statements(&function.body, each);
    }
    statements(block, each);
}

/// Every word of `text` that could be a Luau name, whatever it names, so nothing a template
/// uses is missed.
fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    let is_part = |character: char| character.is_ascii_alphanumeric() || character == '_';
    text.split(move |character: char| !is_part(character))
        .filter(|word| word.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_'))
}

impl<'a> OwnNames<'a> {
    /// The own names of the module `block`, built in `arena`.
    pub fn of(arena: &Arena<'a>, block: &[Stmt<'a>]) -> OwnNames<'a> {
        // Every field local is declared, as a parameter or a local, so one walk over the
        // statements finds them all, with the other declared names and the templates.
        let mut fields: BTreeSet<&'a str> = BTreeSet::new();
        let mut declared = Vec::new();
        let mut templates = Vec::new();
        walk(arena, block, &mut |found| match found {
            Found::Declared(Name::Field(field)) => {
                fields.insert(field);
            }
            Found::Declared(name) => declared.push(name),
            Found::Template(text) => templates.push(text),
        });
        let mut names = OwnNames { fields: HashMap::new(), symbols: HashMap::new() };
        if fields.is_empty() && arena.symbols.is_empty() {
            return names;
        }

        let own: HashSet<&str> = fields.iter().copied().chain(arena.symbols.iter().map(String::as_str)).collect();
        let mut taken = Taken::new(&own);
        for expr in &arena.exprs {
            if let Expr::Name(name) = expr {
                taken.note_name(name);
            }
        }
        for name in &declared {
            taken.note_name(name);
        }
        for word in templates.iter().flat_map(|text| identifiers(text)) {
            taken.note(word);
        }

        let mut chosen: HashSet<String> = HashSet::new();
        // None keeps the spelling `text`; otherwise the first free numbered name.
        let mut choose = |text: &str| -> Option<String> {
            if !taken.names.contains(text) && chosen.insert(text.to_string()) {
                return None;
            }
            let free = (1..)
                .map(|number| format!("{text}_{number}"))
                .find(|candidate| {
                    !taken.names.contains(candidate.as_str())
                        && !own.contains(candidate.as_str())
                        && !chosen.contains(candidate)
                })
                .expect("some numbered name is free");
            chosen.insert(free.clone());
            Some(free)
        };
        for (id, text) in arena.symbols.iter().enumerate() {
            if let Some(free) = choose(text) {
                names.symbols.insert(id as u32, free);
            }
        }
        for field in fields {
            if let Some(free) = choose(field) {
                names.fields.insert(field, free);
            }
        }
        names
    }

    /// How the local of `field` is printed.
    pub fn field<'t>(&'t self, field: &'t str) -> &'t str {
        self.fields.get(field).map_or(field, String::as_str)
    }

    /// How the symbol `id`, spelled `text`, is printed.
    pub fn symbol<'t>(&'t self, id: u32, text: &'t str) -> &'t str {
        self.symbols.get(&id).map_or(text, String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::luau::{Ast, Compile, Function, TypedName, local};

    #[test]
    fn a_taken_name_moves_to_the_first_number_nothing_else_uses() {
        let ast = Ast::default();
        let block = vec![
            Stmt::Verbatim("local Stream_2 = 1".into()),
            Stmt::Function {
                name: Name::Fixed("Write"),
                function: Function::new(
                    Compile::Interpreted,
                    vec![
                        TypedName::new(Name::Fixed("Stream"), "buffer"),
                        TypedName::new(Name::Field("Stream"), "number"),
                        TypedName::new(Name::Field("Stream_1"), "number"),
                        TypedName::new(Name::Field("Kind"), "number"),
                    ],
                    Some("()".into()),
                    vec![local(Name::Fixed("Cursor"), ast.name(Name::Field("Kind")))],
                ),
            },
        ];
        let arena = ast.finish();
        let names = OwnNames::of(&arena, &block);
        assert_eq!(names.field("Stream"), "Stream_3", "Stream_1 is a field and Stream_2 a template's local");
        assert_eq!(names.field("Stream_1"), "Stream_1");
        assert_eq!(names.field("Kind"), "Kind");
    }

    #[test]
    fn a_numbered_name_longer_than_any_own_name_is_still_seen() {
        let ast = Ast::default();
        let block = vec![
            Stmt::Verbatim("local Kind_1 = 1".into()),
            Stmt::Function {
                name: Name::Fixed("Write"),
                function: Function::new(
                    Compile::Interpreted,
                    vec![TypedName::new(Name::Fixed("Kind"), "number"), TypedName::new(Name::Field("Kind"), "number")],
                    Some("()".into()),
                    Vec::new(),
                ),
            },
        ];
        let arena = ast.finish();
        assert_eq!(OwnNames::of(&arena, &block).field("Kind"), "Kind_2", "a template's local is Kind_1");
    }

    #[test]
    fn a_field_shaped_like_a_temporary_moves_only_when_the_temporary_exists() {
        let ast = Ast::default();
        let block = vec![Stmt::Function {
            name: Name::Fixed("Write"),
            function: Function::new(
                Compile::Interpreted,
                vec![TypedName::new(Name::Field("S12"), "number"), TypedName::new(Name::Field("V3"), "number")],
                Some("()".into()),
                vec![local(Name::Temp('S', 12), ast.number(0))],
            ),
        }];
        let arena = ast.finish();
        let names = OwnNames::of(&arena, &block);
        assert_eq!(names.field("S12"), "S12_1");
        assert_eq!(names.field("V3"), "V3");
    }

    #[test]
    fn symbols_spelled_alike_or_like_a_fixed_name_print_apart() {
        let ast = Ast::default();
        let table = ast.symbol("enum names", "ReadA_NAMES".into());
        let reader = ast.symbol("reader", "ReadA_NAMES".into());
        let coded = ast.symbol("reader", "ReadCoded".into());
        let Name::Symbol(table) = table else { panic!("a symbol") };
        let Name::Symbol(reader) = reader else { panic!("a symbol") };
        let Name::Symbol(coded) = coded else { panic!("a symbol") };
        let block = vec![
            Stmt::Verbatim("local function ReadCoded() end".into()),
            Stmt::Function {
                name: Name::Symbol(coded),
                function: Function::new(
                    Compile::Interpreted,
                    vec![TypedName::new(Name::Field("ReadA_NAMES"), "number")],
                    Some("()".into()),
                    Vec::new(),
                ),
            },
        ];
        let arena = ast.finish();
        let names = OwnNames::of(&arena, &block);
        assert_eq!(names.symbol(table, "ReadA_NAMES"), "ReadA_NAMES", "the first made keeps its spelling");
        assert_eq!(names.symbol(reader, "ReadA_NAMES"), "ReadA_NAMES_1");
        assert_eq!(names.symbol(coded, "ReadCoded"), "ReadCoded_1", "a template declares ReadCoded");
        assert_eq!(names.field("ReadA_NAMES"), "ReadA_NAMES_2", "a field stays clear of every symbol");
    }
}
