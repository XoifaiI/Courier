//! Folding: each pair of braces that spans lines folds, so a declaration, a union's variant or a
//! function's results can be closed. Read from the tokens alone, so it works while the schema does
//! not parse.

use courier_compiler::schema::{Token, tokenize};
use lsp_types::{FoldingRange, FoldingRangeKind};

/// A fold from each `{` to its `}` when they are on different lines. An unclosed `{` folds to the
/// last line.
pub fn folding_ranges(text: &str) -> Vec<FoldingRange> {
    let Ok(tokens) = tokenize(text) else { return Vec::new() };
    let last_line = tokens.last().map_or(1, |end| end.span.line);
    let mut open = Vec::new();
    let mut folds = Vec::new();
    let mut fold = |start: u32, end: u32| {
        if end > start {
            // LSP lines count from 0, spans from 1.
            folds.push(FoldingRange {
                start_line: start - 1,
                end_line: end - 1,
                kind: Some(FoldingRangeKind::Region),
                ..FoldingRange::default()
            });
        }
    };
    for spanned in &tokens {
        match spanned.token {
            Token::Symbol("{") => open.push(spanned.span.line),
            Token::Symbol("}") => {
                if let Some(start) = open.pop() {
                    fold(start, spanned.span.line);
                }
            }
            _ => {}
        }
    }
    while let Some(start) = open.pop() {
        fold(start, last_line);
    }
    folds.sort_by_key(|range| (range.start_line, std::cmp::Reverse(range.end_line)));
    folds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braces_on_different_lines_fold() {
        let text = "enum W { A }\nunion U {\n\tDot,\n\tCircle {\n\t\tR: u8,\n\t},\n}\nevent E from Server {\n\tX: u8,";
        let found: Vec<(u32, u32)> =
            folding_ranges(text).into_iter().map(|range| (range.start_line, range.end_line)).collect();
        assert_eq!(found, [(1, 6), (3, 5), (7, 8)], "one line enum does not fold; an unclosed brace folds to the end");
    }
}
