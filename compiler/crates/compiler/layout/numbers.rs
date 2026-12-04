//! Bit widths, quantization steps and event id codes.

/// The bits that hold every number in `0..=max`; at least one.
pub fn bits_for(max: u64) -> u32 {
    (64 - max.leading_zeros()).max(1)
}

/// How many `step`s span `min..max`, rounded up. A range of whole steps gains none from
/// rounding error.
pub fn float_steps(min: f64, max: f64, step: f64) -> u64 {
    ((max - min) / step - 1e-9).ceil() as u64
}

/// The fewest bits whose `2^bits - 2` steps reach `3√2 / radians`, the steps a value needs
/// for an error of at most `degrees` when a step's error is at most `3√2 / steps` radians.
fn step_bits(degrees: f64) -> u32 {
    let needed = (3.0 * std::f64::consts::SQRT_2 / degrees.to_radians()).ceil() as u64;
    bits_for(needed + 1)
}

/// How many steps each of a rotation's three sent quaternion components is split into, for
/// an error of at most `degrees`: `2^bits - 2`, for 4 to 16 bits.
pub fn rotation_steps(degrees: f64) -> u32 {
    let bits = step_bits(degrees).clamp(4, 16);
    (1 << bits) - 2
}

/// How many steps each of a unit vector's two octahedral coordinates is split into, for an
/// error of at most `degrees`: `2^bits - 2`, even so that the middle step is 0 and the axes
/// are sent exactly. Rounding moves each coordinate at most a step's half, `1 / steps` of its
/// range of 2, and turning the coordinates back into a direction stretches a move by at most
/// 3 (on the cube's diagonals), so the error is at most `3√2 / steps` radians.
pub fn unit_steps(degrees: f64) -> u32 {
    (1 << step_bits(degrees)) - 2
}

/// The most bits an event's id takes past the fewest that number every symbol of its channel:
/// a cold event's id grows by at most this many, and a reader's table of ids by `2^this`.
pub const MAX_ID_GROWTH: u32 = 2;

/// Event ids as a prefix code, read from the low bit up. Symbol 0 ends a frame, and the rest
/// are a channel's events in order. Each takes about `log2` of its share of the weights, as a
/// Huffman code limited to `MAX_ID_GROWTH` bits past the even width; equal weights make the
/// code truncated binary, all widths within one bit.
///
/// The end of a frame has one of the shortest codes, all zeros: a reader stops on it once
/// fewer bits are left than any code takes, and the zero bits at the end of the frame's last
/// byte, as few as the shortest code, must read as it.
///
/// A channel of one event whose message takes at least `MIN_UNNAMED_BITS` sends no ids (see
/// `IdCodes::unsent`): its frame is its messages back to back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdCodes {
    /// Each symbol's code.
    codes: Vec<IdCode>,
    /// The widest code: a reader looks a code up in a table of every window this wide.
    pub bits: u32,
}

/// One symbol's code: its bits, read from the low bit up, and how many there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdCode {
    pub code: u32,
    pub width: u32,
}

/// The fewest bits a channel's lone event must take to be sent with no id: more than the zero
/// bits at the end of a frame's last byte, so a reader stops once fewer than a message's are
/// left, without an end to read.
pub const MIN_UNNAMED_BITS: u32 = 8;

impl IdCodes {
    /// The codes of a channel of one event that sends no ids: the event's and the end's are
    /// empty, and nothing in a frame ends it.
    pub fn unsent() -> IdCodes {
        IdCodes { codes: vec![IdCode { code: 0, width: 0 }; 2], bits: 0 }
    }

    /// Whether messages start with their event's id.
    pub fn are_sent(&self) -> bool {
        self.bits > 0
    }

    /// The codes of a channel whose events have these weights, in order.
    pub fn new(weights: &[f64]) -> IdCodes {
        if weights.is_empty() {
            return IdCodes { codes: vec![IdCode { code: 0, width: 1 }], bits: 1 };
        }
        let even = bits_for(weights.len() as u64);
        // The end weighs as much as the heaviest event, so it is among the shortest already.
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
            return IdCodes { codes, bits };
        }
        IdCodes { codes: canonical_codes(&widths), bits }
    }

    /// Whether every code is as wide, and so each symbol's code is the symbol itself.
    pub fn is_even(&self) -> bool {
        self.codes.iter().all(|code| code.width == self.bits)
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
/// packages, built over `limit` rounds, hold the symbol. Needs at least two symbols and
/// `2^limit` at least their number.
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

/// A package of package-merge: symbols that are paired at one round, and their summed weight.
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

/// The low `bits` bits set, at most 32 of them.
pub fn mask(bits: u32) -> u64 {
    if bits >= 32 { u64::from(u32::MAX) } else { (1 << bits) - 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_cover_their_maximum() {
        assert_eq!(bits_for(0), 1);
        assert_eq!(bits_for(1), 1);
        assert_eq!(bits_for(255), 8);
        assert_eq!(bits_for(256), 9);
        assert_eq!(bits_for(u64::from(u32::MAX)), 32);
    }

    #[test]
    fn whole_step_ranges_gain_no_step() {
        assert_eq!(float_steps(-100.0, 100.0, 0.01), 20000);
        assert_eq!(float_steps(0.0, 1.0, 0.3), 4);
    }

    #[test]
    fn rotation_steps_are_even_and_tighten_with_precision() {
        for degrees in [45.0, 2.0, 0.5, 0.25, 0.001] {
            assert_eq!(rotation_steps(degrees) % 2, 0);
        }
        assert!(rotation_steps(0.25) > rotation_steps(0.5));
    }

    #[test]
    fn unit_steps_are_even_and_keep_the_error_within_the_degrees() {
        for degrees in [45.0, 10.0, 2.0, 0.25, 0.1, 0.001] {
            let steps = unit_steps(degrees);
            assert_eq!(steps % 2, 0, "{degrees}");
            assert!(3.0 * std::f64::consts::SQRT_2 / f64::from(steps) <= degrees.to_radians(), "{degrees}");
            // One bit fewer would not do.
            let fewer = (steps + 2) / 2 - 2;
            assert!(3.0 * std::f64::consts::SQRT_2 / f64::from(fewer) > degrees.to_radians(), "{degrees}");
        }
        assert_eq!(unit_steps(0.25), 1022);
    }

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
        assert!(ids.bits <= even + MAX_ID_GROWTH);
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
        assert!(ids.bits <= bits_for(50) + MAX_ID_GROWTH);
        let kraft: f64 = (0..51).map(|symbol| 0.5f64.powi(ids.code(symbol).width as i32)).sum();
        assert!((kraft - 1.0).abs() < 1e-12, "{kraft}");
    }
}
