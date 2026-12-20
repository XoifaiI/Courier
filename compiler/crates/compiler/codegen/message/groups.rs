//! Groups: small values that share bits as the digits of one number. Three values from 0
//! to 4 take 7 bits as `a + 5b + 25c`, not 9 as three fields of 3 bits each.
//!
//! A group of more than 32 bits is kept in two leaves, its low and high words.

use super::read::{ReadContext, Reader};
use super::segments::HeadSize;
use super::values::{Limit, limits_test};
use super::write::{Writer, local_number};
use super::{CARRY, WORD};
use crate::layout::{LeafSlot, NodeId};
use crate::luau::builtins::{FLOOR, RSHIFT};
use crate::luau::{Ast, Block, ExprId, Name, assign, local, when};

impl<'a> Writer<'_, '_, 'a> {
    /// Packs each included group's digits into its leaves. A group is included by its low leaf.
    /// A leaf with `predeclared` set already has its local, so it is assigned, not declared.
    pub(super) fn store_groups(
        &self,
        node: NodeId,
        locals: &[Name<'a>],
        include: &dyn Fn(usize) -> bool,
        predeclared: &[bool],
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for group in emitter.layout.groups(node).iter().filter(|group| include(group.low.index())) {
            let terms: Vec<ExprId> = group
                .members
                .iter()
                .map(|member| {
                    let value = ast.name(locals[member.index()]);
                    let digit = emitter.layout.leaf(node, *member).digit().expect("a group's member is a digit");
                    if digit.place == 1 { value } else { ast.mul(value, ast.number(digit.place as f64)) }
                })
                .collect();
            let packed = ast.sum(terms);
            let low = group.low.index();
            match group.high {
                None => out.push(self.bind(low, locals, packed, predeclared)),
                Some(high) => {
                    let high = high.index();
                    let whole = emitter.temp('R');
                    out.push(local_number(whole, packed));
                    let high_word = ast.invoke(FLOOR, [ast.mul(ast.name(whole), ast.number(CARRY))]);
                    out.push(self.bind(high, locals, high_word, predeclared));
                    let low_word = ast.sub(ast.name(whole), ast.mul(ast.name(locals[high]), ast.number(WORD)));
                    out.push(self.bind(low, locals, low_word, predeclared));
                }
            }
        }
        out
    }
}

/// Groups split back into their digits: the statements that split them, for each leaf its
/// digit's value if it is a member, and the range checks the groups still need.
pub(super) struct GroupReads<'a> {
    pub(super) statements: Block<'a>,
    pub(super) digits: Vec<Option<ExprId>>,
    pub(super) limits: Vec<Limit<'a>>,
}

/// If `floor(q / base) == (q * magic) >> shift` holds for every integer `0 <= q <= max_dividend`
/// with `max_dividend * magic <= u32::MAX`, returns `Some((magic, shift))`.
pub(super) fn magic_div(base: u64, max_dividend: u64) -> Option<(u64, u32)> {
    if base < 2 || max_dividend == 0 {
        return None;
    }
    if base.is_power_of_two() {
        return Some((1, base.trailing_zeros()));
    }
    for shift in 1..=31u32 {
        let power = 1u128 << shift;
        let base128 = u128::from(base);
        let magic = power.div_ceil(base128);
        let err = magic * base128 - power;
        if u128::from(max_dividend) * magic > u128::from(u32::MAX) {
            break;
        }
        if u128::from(max_dividend) * err < power {
            return Some((magic as u64, shift));
        }
    }
    None
}

/// If `math.floor(q * inv) == q / base` holds for every integer `0 <= q <= max_dividend` in
/// IEEE-754 f64 arithmetic, returns `Some(inv)`. Used for >32-bit group dividends where 32-bit
/// `bit32.rshift(q * magic, shift)` does not apply (`vmulsd` + `vroundsd` beats `vdivsd`).
pub(super) fn f64_reciprocal_div(base: u64, max_dividend: u64) -> Option<f64> {
    if base < 2 || max_dividend == 0 {
        return None;
    }
    let exact_ge = |candidate: f64| -> bool {
        let bits = candidate.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32;
        if exp == 0 || exp == 0x7ff {
            return false;
        }
        let mantissa = u128::from((bits & 0x000f_ffff_ffff_ffff) | (1u64 << 52));
        let shift = (1023 + 52 - exp) as u32;
        shift < 128 && mantissa.checked_mul(u128::from(base)).is_some_and(|p| p >= (1u128 << shift))
    };
    let mut inv = 1.0_f64 / (base as f64);
    if !exact_ge(inv) {
        inv = f64::from_bits(inv.to_bits() + 1);
    }
    if !exact_ge(inv) {
        return None;
    }
    let q_max = max_dividend / base;
    let margin = u128::from(q_max + 2).checked_mul(u128::from(base))?.checked_mul(3)?;
    if margin >= (1u128 << 53) {
        return None;
    }
    let check_hi = (q_max * base + (base - 1)).min(max_dividend);
    if ((check_hi as f64) * inv).floor() as u64 != check_hi / base {
        return None;
    }
    if q_max > 0 {
        let prev_rem = (q_max - 1) * base + (base - 1);
        if ((prev_rem as f64) * inv).floor() as u64 != q_max - 1 {
            return None;
        }
        if (((q_max * base) as f64) * inv).floor() as u64 != q_max {
            return None;
        }
    }
    Some(inv)
}

/// Emits exact integer floor division `dividend // base` for `0 <= dividend <= max_dividend`,
/// preferring 32-bit shift/multiply, then an exact IEEE-754 f64 reciprocal, then `//`.
pub(super) fn div_by_base<'a>(ast: &Ast<'a>, dividend: ExprId, base: u64, max_dividend: u64) -> ExprId {
    match magic_div(base, max_dividend) {
        Some((1, shift)) => ast.invoke(RSHIFT, [dividend, ast.number(shift)]),
        Some((magic, shift)) => ast.invoke(RSHIFT, [ast.mul(dividend, ast.number(magic as f64)), ast.number(shift)]),
        None => match f64_reciprocal_div(base, max_dividend) {
            Some(inv) => ast.invoke(FLOOR, [ast.mul(dividend, ast.number(inv))]),
            None => ast.floor_div(dividend, ast.number(base as f64)),
        },
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Splits each group back into its digits, returning any range checks for the caller to
    /// combine with the node's leaf checks.
    ///
    /// `part` reads a low or high leaf; `only` picks one group, for a wide head.
    pub(super) fn group_reads(
        &self,
        node: NodeId,
        part: impl Fn(LeafSlot) -> ExprId,
        checked: bool,
        only: Option<usize>,
    ) -> GroupReads<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        let mut digits = vec![None; emitter.layout.leaves(node).len()];
        let mut limits = Vec::new();
        for (group_index, group) in emitter.layout.groups(node).iter().enumerate() {
            if only.is_some_and(|only| only != group_index) {
                continue;
            }
            let packed = match group.high {
                None => part(group.low),
                Some(high) => ast.add(part(group.low), ast.mul(part(high), ast.number(WORD))),
            };
            let mut quotient = emitter.temp('R');
            out.push(local_number(quotient, packed));
            if self.checks_values() && !checked {
                limits.push(Limit { stored: quotient, max: group.product - 1 });
            }
            let mut max_dividend = match group.high {
                None => {
                    let low_bits = emitter.layout.leaf(node, group.low).bits();
                    if low_bits < 32 { (1u64 << low_bits) - 1 } else { u64::from(u32::MAX) }
                }
                Some(high) => {
                    let total_bits = 32 + emitter.layout.leaf(node, high).bits();
                    if total_bits < 64 { (1u64 << total_bits) - 1 } else { u64::MAX }
                }
            };
            for (member_index, member) in group.members.iter().enumerate() {
                let digit = emitter.layout.leaf(node, *member).digit().expect("a group's member is a digit");
                if member_index + 1 == group.members.len() {
                    digits[member.index()] = Some(ast.name(quotient));
                    break;
                }
                let next = emitter.temp('Q');
                let div = div_by_base(ast, ast.name(quotient), digit.base, max_dividend);
                out.push(local(next, div));
                let rest = ast.sub(ast.name(quotient), ast.mul(ast.name(next), ast.number(digit.base as f64)));
                digits[member.index()] = Some(rest);
                quotient = next;
                max_dividend /= digit.base;
            }
        }
        GroupReads { statements: out, digits, limits }
    }

    /// Sets the local of each enum of a node that has one value, which takes no bits: its value is
    /// known without reading.
    pub(super) fn read_constant_enums(&self, node: NodeId, locals: &[Name<'a>]) -> Block<'a> {
        let ast = self.emitter.ast;
        let leaves = self.emitter.layout.leaves(node);
        leaves
            .iter()
            .zip(locals)
            .filter_map(|(leaf, name)| {
                let only = self.emitter.schema.enumeration(leaf.constant_enum()?).values[0].to_string();
                Some(assign(ast.name(*name), ast.string(only)))
            })
            .collect()
    }

    /// Reads a node's groups into their members' locals, once its low and high leaves are read.
    /// For `HeadSize::Whole`, returns the limits so `read_head` combines them with leaf limits;
    /// for `HeadSize::Segments`, checks each group in its own block.
    pub(super) fn read_groups(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &[Name<'a>],
        size: HeadSize,
    ) -> (Vec<Block<'a>>, Vec<Limit<'a>>) {
        let ast = self.emitter.ast;
        let leaves = self.emitter.layout.leaves(node);
        let groups = self.emitter.layout.groups(node).len();
        // A head read in segments reads each group in its own block, to keep the locals few.
        let passes: Vec<Option<usize>> = match size {
            HeadSize::Whole => vec![None],
            HeadSize::Segments => (0..groups).map(Some).collect(),
        };
        let mut out = Vec::new();
        let mut deferred = Vec::new();
        for pass in passes {
            let part = |slot: LeafSlot| ast.name(locals[slot.index()]);
            let GroupReads { statements: mut split, digits, limits } =
                self.group_reads(node, part, context.checked, pass);
            for ((leaf, name), digit) in leaves.iter().zip(locals).zip(digits) {
                if let Some(digit) = digit {
                    split.push(assign(ast.name(*name), self.leaf_value(context, leaf, digit)));
                }
            }
            if size == HeadSize::Segments {
                if let Some(test) = limits_test(ast, &limits) {
                    split.push(when(test, vec![self.refuse()]));
                }
            } else {
                deferred.extend(limits);
            }
            out.push(split);
        }
        (out, deferred)
    }
}

#[cfg(test)]
mod tests {
    use super::{f64_reciprocal_div, magic_div};

    #[test]
    fn f64_reciprocal_div_is_exact_at_boundaries() {
        let inv = f64_reciprocal_div(2049, 129_037_854_734).expect("37-bit group uses f64 reciprocal");
        for q in [0u64, 1, 2048, 2049, 2050, 4097, 4098, 62_976_014 * 2049, 62_976_014 * 2049 + 2048, 129_037_854_734] {
            assert_eq!(((q as f64) * inv).floor() as u64, q / 2049, "q={q}");
        }
        assert_eq!(f64_reciprocal_div(2049, u64::MAX), None, "past 53-bit exactness falls back to //");
    }

    #[test]
    fn magic_div_is_exact_for_every_dividend_up_to_max() {
        for (base, max) in
            [(3, 4095), (5, 4095), (6, 31), (7, 1023), (21, 1023), (33, 8191), (65, 4095), (71, 4095), (99, 1023)]
        {
            let (magic, shift) = magic_div(base, max).expect("small base/max has a 32-bit magic multiplier");
            assert!(max * magic <= u64::from(u32::MAX));
            for q in 0..=max {
                assert_eq!((q * magic) >> shift, q / base, "mismatch for q={q}, base={base}");
            }
        }
        assert_eq!(magic_div(8, 4095), Some((1, 3)));
    }
}
