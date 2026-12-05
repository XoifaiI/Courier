//! Keeps the VS Code grammar's word lists equal to the compiler's: every keyword and built-in
//! type the parser accepts is coloured, and the grammar names no word the parser does not
//! accept. The grammar's word lists are its `\b(one|two)` alternations; `[ui][0-9]+`, the
//! sized ints, is a pattern rather than a word.

use std::collections::BTreeSet;

use courier_compiler::schema::{BuiltInType, Keyword};

const GRAMMAR: &str = include_str!("../../../editors/vscode/syntaxes/courier.tmLanguage.json");

/// Every word in the grammar's `\b(...)` alternations, as the JSON spells them.
fn grammar_words() -> BTreeSet<&'static str> {
    let mut words = BTreeSet::new();
    for group in GRAMMAR.split("\\\\b(").skip(1) {
        let Some(end) = group.find(')') else { continue };
        for word in group[..end].split('|') {
            if word.chars().all(|character| character.is_ascii_alphanumeric() || character == '_') {
                words.insert(word);
            }
        }
    }
    words
}

#[test]
fn the_grammar_colours_every_word_the_compiler_accepts_and_no_other() {
    let mut compiler: BTreeSet<&str> = Keyword::ALL.iter().map(|keyword| keyword.text()).collect();
    compiler.extend(BuiltInType::ALL.iter().map(|built_in| built_in.text()));
    assert_eq!(grammar_words(), compiler);
}
