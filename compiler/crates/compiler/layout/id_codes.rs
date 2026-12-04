//! Event ids as a prefix code: which id each event of a channel is sent as.

use super::numbers::bits_for;

/// The most bits an event's id takes past the fewest bits that can number every symbol of its
/// channel: a cold event's id grows by at most this many, and a reader's table of ids by
/// `2^this`.
pub const MAX_ID_GROWTH: u32 = 2;

/// The fewest bits a channel's lone event must take to be sent with no id (see the layout module
/// doc for why).
pub const MIN_BITS_WITHOUT_ID: u32 = 8;

/// Event ids as a prefix code, read from the low bit up. Symbol 0 ends a frame, and the rest
/// are a channel's events in order. Each takes about -log2 of its share of the weights, as a
/// Huffman code limited to `MAX_ID_GROWTH` bits past the even width; equal weights make the
/// code truncated binary, all widths within one bit.
///
/// The end of a frame has one of the shortest codes, all zeros. A channel of one event that
/// takes `MIN_BITS_WITHOUT_ID` or more sends no ids (`IdCodes::without_ids`). The layout
/// module doc says how a reader stops in either case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdCodes {
    /// Each symbol's code.
    codes: Vec<IdCode>,
}

/// One symbol's code: its bits, read from the low bit up, and how many there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdCode {
    pub code: u32,
    pub width: u32,
}

impl IdCodes {
    /// The codes of a channel of one event that sends no ids: the event's and the end's are
    /// empty, and nothing in a frame ends it.
    pub fn without_ids() -> IdCodes {
        IdCodes { codes: vec![IdCode { code: 0, width: 0 }; 2] }
    }

    /// Whether messages start with their event's id.
    pub fn sends_ids(&self) -> bool {
        self.bits() > 0
    }

    /// The widest code: a reader looks a code up in a table of every window this wide.
    pub fn bits(&self) -> u32 {
        self.codes.iter().map(|code| code.width).max().expect("there are symbols")
    }

    /// The codes of a channel whose events have these weights, in order. With no events, the only
    /// code is the end's, one bit wide.
    pub fn new(weights: &[f64]) -> IdCodes {
        if weights.is_empty() {
            return IdCodes { codes: vec![IdCode { code: 0, width: 1 }] };
        }
        let even = bits_for(weights.len() as u64);
        // The end weighs as much as the heaviest event, so it should have a shortest code. A tie in
        // the widths may leave it a wider one, so the swap below gives it a shortest.
        let heaviest = weights.iter().copied().fold(0.0, f64::max);
        let mut all = vec![heaviest];
        all.extend_from_slice(weights);
        let mut widths = limited_huffman(&all, even + MAX_ID_GROWTH);
        let shortest = *widths.iter().min().expect("there are symbols");
        let at = widths.iter().position(|width| *width == shortest).expect("the shortest is there");
        widths.swap(0, at);
        let bits = *widths.iter().max().expect("there are symbols");
        // Equal widths: each code is the symbol itself, so a reader takes the id as read.
        if widths.iter().all(|width| *width == bits) {
            let codes = (0..all.len() as u32).map(|symbol| IdCode { code: symbol, width: bits }).collect();
            return IdCodes { codes };
        }
        IdCodes { codes: canonical_codes(&widths) }
    }

    /// Whether every code is as wide, and so each symbol's code is the symbol itself.
    pub fn is_even(&self) -> bool {
        self.codes.iter().all(|code| code.width == self.bits())
    }

    /// The fewest bits a code takes: a reader stops once fewer are left.
    pub fn first_bits(&self) -> u32 {
        self.codes.iter().map(|code| code.width).min().expect("there are symbols")
    }

    /// A symbol's code.
    pub fn code(&self, symbol: u32) -> IdCode {
        self.codes[symbol as usize]
    }
}

/// The widths of an optimal prefix code for these weights with none wider than `limit`, by
/// package-merge (Larmore and Hirschberg): each width is how many of the `2n - 2` lightest
/// packages, built over `limit` rounds, hold the symbol. It needs at least two symbols and a
/// `limit` with `2^limit` at least their number.
fn limited_huffman(weights: &[f64], limit: u32) -> Vec<u32> {
    let count = weights.len();
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|a, b| weights[*a].total_cmp(&weights[*b]));
    let leaves: Vec<Package> =
        order.iter().map(|&symbol| Package { weight: weights[symbol], symbols: vec![symbol] }).collect();
    let mut packages = leaves.clone();
    for _ in 1..limit {
        let paired = packages
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[a, b]| Package { weight: a.weight + b.weight, symbols: [&a.symbols[..], &b.symbols].concat() });
        let mut merged: Vec<Package> = leaves.iter().cloned().chain(paired).collect();
        // Stable, so a leaf comes before a package of the same weight.
        merged.sort_by(|a, b| a.weight.total_cmp(&b.weight));
        packages = merged;
    }
    let mut widths = vec![0; count];
    for package in packages.iter().take(2 * count - 2) {
        for &symbol in &package.symbols {
            widths[symbol] += 1;
        }
    }
    widths
}

/// A package of package-merge: the symbols paired into it at one round, and their weights added.
#[derive(Clone)]
struct Package {
    weight: f64,
    symbols: Vec<usize>,
}

/// The canonical prefix code of these widths, each code's bits reversed to be read from the
/// low bit up. The narrowest symbol, the lowest first, gets all zeros.
fn canonical_codes(widths: &[u32]) -> Vec<IdCode> {
    let mut order: Vec<usize> = (0..widths.len()).collect();
    order.sort_by_key(|&symbol| (widths[symbol], symbol));
    let mut codes = vec![IdCode { code: 0, width: 0 }; widths.len()];
    let mut next = 0u32;
    let mut width = widths[order[0]];
    for symbol in order {
        next <<= widths[symbol] - width;
        width = widths[symbol];
        codes[symbol] = IdCode { code: next.reverse_bits() >> (32 - width), width };
        next += 1;
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether no code is the start of another, read from the low bit up.
    fn is_prefix_free(ids: &IdCodes, symbols: u32) -> bool {
        (0..symbols).all(|a| {
            (0..symbols).all(|b| {
                let (a_code, b_code) = (ids.code(a), ids.code(b));
                a == b || a_code.width > b_code.width || b_code.code & ((1 << a_code.width) - 1) != a_code.code
            })
        })
    }

    #[test]
    fn even_weights_make_truncated_binary() {
        for events in 1..40usize {
            let ids = IdCodes::new(&vec![1.0; events]);
            let symbols = events as u32 + 1;
            assert!(is_prefix_free(&ids, symbols), "{events}");
            let widths: Vec<u32> = (0..symbols).map(|symbol| ids.code(symbol).width).collect();
            let even = bits_for(events as u64);
            assert!(widths.iter().all(|width| *width == even || *width + 1 == even), "{events}: {widths:?}");
            // As few bits in all as truncated binary: the shorter codes as many as unused.
            let short = widths.iter().filter(|width| **width < even).count() as u32;
            assert_eq!(short, (1 << even) - symbols, "{events}: {widths:?}");
            assert_eq!(ids.code(0), IdCode { code: 0, width: ids.first_bits() }, "{events}");
        }
    }

    #[test]
    fn heavy_events_take_short_ids_and_the_end_stays_shortest() {
        let mut weights = vec![1.0; 20];
        weights[7] = 32.0;
        weights[3] = 1.0 / 32.0;
        let ids = IdCodes::new(&weights);
        assert!(is_prefix_free(&ids, 21));
        let even = bits_for(20);
        assert_eq!(ids.code(0), IdCode { code: 0, width: ids.first_bits() });
        assert!(ids.code(8).width <= 2, "{:?}", ids.code(8));
        assert!(ids.bits() <= even + MAX_ID_GROWTH);
        // The code a hot event's weights call for is shorter on average than even widths.
        let total: f64 = weights.iter().sum();
        let mean: f64 = weights
            .iter()
            .enumerate()
            .map(|(at, weight)| weight * f64::from(ids.code(at as u32 + 1).width))
            .sum::<f64>()
            / total;
        assert!(mean < f64::from(even) - 1.0, "{mean}");
    }

    #[test]
    fn widths_stay_within_the_limit() {
        let weights: Vec<f64> = (0..50).map(|at| 2f64.powi(at % 30)).collect();
        let ids = IdCodes::new(&weights);
        assert!(is_prefix_free(&ids, 51));
        assert!(ids.bits() <= bits_for(50) + MAX_ID_GROWTH);
        let kraft: f64 = (0..51).map(|symbol| 0.5f64.powi(ids.code(symbol).width as i32)).sum();
        assert!((kraft - 1.0).abs() < 1e-12, "{kraft}");
    }
}
