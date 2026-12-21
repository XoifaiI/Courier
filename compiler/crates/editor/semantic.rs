//! Semantic tokens: what each name is, for the editor to colour where the grammar cannot tell, such
//! as a struct used as a type against an enum, or a field named like a keyword. Keywords,
//! numbers and symbols are left to the grammar. Read from the tokens, with the unit's declarations
//! to tell what a type names, so it works while the schema does not parse.

use std::collections::HashMap;

use courier_compiler::schema::{
    AttributeName, BuiltInType, DeclarationKind, SizedInt, SourceFile, SpannedToken, Token,
};
use lsp_types::{SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokens, SemanticTokensLegend};

use crate::declarations::{NameUse, declarations, is_attribute_name, name_uses};
use crate::source::{lsp_position, tokenize_unit};

/// What a coloured name is. Its token type's number in the legend is its place in `Colour::ALL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colour {
    Enum,
    Struct,
    EnumMember,
    Property,
    Event,
    Function,
    Decorator,
    Type,
    Class,
}

impl Colour {
    /// Every colour, in the order the legend gives their token types.
    const ALL: [Colour; 9] = [
        Colour::Enum,
        Colour::Struct,
        Colour::EnumMember,
        Colour::Property,
        Colour::Event,
        Colour::Function,
        Colour::Decorator,
        Colour::Type,
        Colour::Class,
    ];

    fn token_type(self) -> SemanticTokenType {
        match self {
            Colour::Enum => SemanticTokenType::ENUM,
            Colour::Struct => SemanticTokenType::STRUCT,
            Colour::EnumMember => SemanticTokenType::ENUM_MEMBER,
            Colour::Property => SemanticTokenType::PROPERTY,
            Colour::Event => SemanticTokenType::EVENT,
            Colour::Function => SemanticTokenType::FUNCTION,
            Colour::Decorator => SemanticTokenType::DECORATOR,
            Colour::Type => SemanticTokenType::TYPE,
            Colour::Class => SemanticTokenType::CLASS,
        }
    }

    /// The number the legend gives the colour's token type.
    fn legend_index(self) -> u32 {
        Colour::ALL.iter().position(|&colour| colour == self).expect("every colour is in `ALL`") as u32
    }
}

/// The token modifiers, in the order the legend gives them: each is the bit of its index.
const MODIFIERS: [SemanticTokenModifier; 2] =
    [SemanticTokenModifier::DECLARATION, SemanticTokenModifier::DEFAULT_LIBRARY];

/// The bit of `DECLARATION`, a name where it is declared.
const DECLARATION: u32 = 1;
/// The bit of `DEFAULT_LIBRARY`, a built-in type.
const BUILT_IN: u32 = 2;

/// What the server tells the editor its tokens mean.
pub fn semantic_legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: Colour::ALL.map(Colour::token_type).to_vec(),
        token_modifiers: MODIFIERS.to_vec(),
    }
}

/// The colour of a name `kind` declares.
fn declared_colour(kind: DeclarationKind) -> Colour {
    match kind {
        DeclarationKind::Enum | DeclarationKind::Union => Colour::Enum,
        DeclarationKind::Struct => Colour::Struct,
        DeclarationKind::Event => Colour::Event,
        DeclarationKind::Function => Colour::Function,
    }
}

/// The token type and modifiers of the name at `index`, used as `used` says, if it is coloured.
fn classify(
    tokens: &[SpannedToken],
    index: usize,
    used: Option<NameUse>,
    declared: &HashMap<&str, DeclarationKind>,
) -> Option<(Colour, u32)> {
    let word = tokens[index].token.word()?;
    if is_attribute_name(tokens, index) {
        return AttributeName::from_text(word).map(|_| (Colour::Decorator, 0));
    }
    match used? {
        NameUse::Declaration { kind, .. } => Some((declared_colour(kind), DECLARATION)),
        NameUse::Field { .. } => Some((Colour::Property, DECLARATION)),
        NameUse::Member { .. } => Some((Colour::EnumMember, DECLARATION)),
        NameUse::InstanceClass => Some((Colour::Class, 0)),
        // A keyword outside a field's type is the grammar's.
        NameUse::Type(_) if matches!(tokens[index].token, Token::Keyword(_)) => None,
        NameUse::Type(name) => {
            if let Some(&kind) = declared.get(name) {
                Some((declared_colour(kind), 0))
            } else if BuiltInType::from_text(name).is_some()
                || SizedInt::parse(name).is_some_and(SizedInt::is_supported)
            {
                Some((Colour::Type, BUILT_IN))
            } else {
                None
            }
        }
    }
}

/// The semantic tokens of the current file, in the LSP's relative encoding.
pub fn semantic_tokens_unit(files: &[SourceFile], current: usize) -> SemanticTokens {
    let Some(text) = files.get(current).map(|file| file.text) else { return SemanticTokens::default() };
    let unit = tokenize_unit(files);
    let tokens = &unit[current];
    let declared: HashMap<&str, DeclarationKind> = unit
        .iter()
        .flat_map(|file| declarations(file))
        .map(|declaration| (declaration.name, declaration.kind))
        .collect();
    let mut data = Vec::new();
    let (mut line, mut start) = (0, 0);
    for (index, used) in name_uses(tokens).into_iter().enumerate() {
        let Some((colour, modifiers)) = classify(tokens, index, used, &declared) else { continue };
        let position = lsp_position(text, tokens[index].span);
        let length = tokens[index].token.word().map_or(0, |word| word.encode_utf16().count()) as u32;
        let delta_start = if position.line == line { position.character - start } else { position.character };
        data.push(SemanticToken {
            delta_line: position.line - line,
            delta_start,
            length,
            token_type: colour.legend_index(),
            token_modifiers_bitset: modifiers,
        });
        (line, start) = (position.line, position.character);
    }
    SemanticTokens { result_id: None, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each coloured token of `text` as its absolute line and column, its type and modifiers.
    fn coloured(text: &str) -> Vec<(u32, u32, SemanticTokenType, u32)> {
        let found = semantic_tokens_unit(&[SourceFile { name: "A.courier", text }], 0);
        let (mut line, mut start) = (0, 0);
        found
            .data
            .iter()
            .map(|token| {
                if token.delta_line > 0 {
                    start = 0;
                }
                line += token.delta_line;
                start += token.delta_start;
                let colour = Colour::ALL[token.token_type as usize];
                (line, start, colour.token_type(), token.token_modifiers_bitset)
            })
            .collect()
    }

    #[test]
    fn each_name_is_coloured_as_what_it_is() {
        let text = "enum W { Sword }\nstruct P { end: W, I: Instance(Part), N: u12 @sorted }\nevent E from Server { Q: P }\nfunction F from Client {} -> {}";
        let expected = [
            (0, 5, SemanticTokenType::ENUM, DECLARATION),
            (0, 9, SemanticTokenType::ENUM_MEMBER, DECLARATION),
            (1, 7, SemanticTokenType::STRUCT, DECLARATION),
            (1, 11, SemanticTokenType::PROPERTY, DECLARATION),
            (1, 16, SemanticTokenType::ENUM, 0),
            (1, 19, SemanticTokenType::PROPERTY, DECLARATION),
            (1, 22, SemanticTokenType::TYPE, BUILT_IN),
            (1, 31, SemanticTokenType::CLASS, 0),
            (1, 38, SemanticTokenType::PROPERTY, DECLARATION),
            (1, 41, SemanticTokenType::TYPE, BUILT_IN),
            (1, 46, SemanticTokenType::DECORATOR, 0),
            (2, 6, SemanticTokenType::EVENT, DECLARATION),
            (2, 22, SemanticTokenType::PROPERTY, DECLARATION),
            (2, 25, SemanticTokenType::STRUCT, 0),
            (3, 9, SemanticTokenType::FUNCTION, DECLARATION),
        ];
        assert_eq!(coloured(text), expected);
    }

    #[test]
    fn unsupported_sized_ints_and_attribute_names_are_classified_accurately() {
        let text = "struct view { X: u33 }\nevent E from Server { A: u8[..4] @view }";
        let expected = [
            (0, 7, SemanticTokenType::STRUCT, DECLARATION),
            (0, 14, SemanticTokenType::PROPERTY, DECLARATION),
            (1, 6, SemanticTokenType::EVENT, DECLARATION),
            (1, 22, SemanticTokenType::PROPERTY, DECLARATION),
            (1, 25, SemanticTokenType::TYPE, BUILT_IN),
            (1, 34, SemanticTokenType::DECORATOR, 0),
        ];
        assert_eq!(coloured(text), expected);
    }
}
