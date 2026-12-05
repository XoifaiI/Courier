//! Groups: small values that share bits as the digits of one number. Three values from 0
//! to 4 take 7 bits as `a + 5b + 25c`, not 9 as three fields of 3 bits each.
//!
//! A group of more than 32 bits is kept in two leaves, its low and high words.

use super::read::{ReadContext, Reader};
use super::segments::HeadSize;
use super::write::{Writer, local_number};
use super::{CARRY, WORD};
use crate::layout::{LeafSlot, NodeId};
use crate::luau::builtins::FLOOR;
use crate::luau::{Block, ExprId, Name, assign, local, when};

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

/// Groups split back into their digits: the statements that split them, and for each leaf its
/// digit's value, if it is a member.
pub(super) struct GroupReads<'a> {
    pub(super) statements: Block<'a>,
    pub(super) digits: Vec<Option<ExprId>>,
}

impl<'a> Reader<'_, '_, 'a> {
    /// Splits each group back into its digits, refusing a packed number above the group's
    /// largest where the reader checks values.
    ///
    /// `part` reads a low or high leaf; `only` picks one group, for a wide head.
    pub(super) fn group_reads(
        &self,
        node: NodeId,
        part: impl Fn(LeafSlot) -> ExprId,
        refuse: impl Fn() -> Block<'a>,
        only: Option<usize>,
    ) -> GroupReads<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        let mut digits = vec![None; emitter.layout.leaves(node).len()];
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
            if self.checks_values() {
                out.push(when(ast.gt(ast.name(quotient), ast.number((group.product - 1) as f64)), refuse()));
            }
            for (member_index, member) in group.members.iter().enumerate() {
                let digit = emitter.layout.leaf(node, *member).digit().expect("a group's member is a digit");
                if member_index + 1 == group.members.len() {
                    digits[member.index()] = Some(ast.name(quotient));
                    break;
                }
                let next = emitter.temp('Q');
                // Floor division by the base. Measured: a multiplication by a rounded-up
                // reciprocal split three digits in 18.5 ns against 19.6, not worth the extra code.
                out.push(local(next, ast.floor_div(ast.name(quotient), ast.number(digit.base as f64))));
                let rest = ast.sub(ast.name(quotient), ast.mul(ast.name(next), ast.number(digit.base as f64)));
                digits[member.index()] = Some(rest);
                quotient = next;
            }
        }
        GroupReads { statements: out, digits }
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
    /// Returns one block for the whole head, or one per group when the head is read in segments.
    pub(super) fn read_groups(
        &self,
        context: ReadContext<'a>,
        node: NodeId,
        locals: &[Name<'a>],
        size: HeadSize,
    ) -> Vec<Block<'a>> {
        let ast = self.emitter.ast;
        let leaves = self.emitter.layout.leaves(node);
        let groups = self.emitter.layout.groups(node).len();
        // A head read in segments reads each group in its own block, to keep the locals few.
        let passes: Vec<Option<usize>> = match size {
            HeadSize::Whole => vec![None],
            HeadSize::Segments => (0..groups).map(Some).collect(),
        };
        let mut out = Vec::new();
        for pass in passes {
            let part = |slot: LeafSlot| ast.name(locals[slot.index()]);
            let GroupReads { statements: mut split, digits } =
                self.group_reads(node, part, || vec![self.refuse()], pass);
            for ((leaf, name), digit) in leaves.iter().zip(locals).zip(digits) {
                if let Some(digit) = digit {
                    split.push(assign(ast.name(*name), self.leaf_value(context, leaf, digit)));
                }
            }
            out.push(split);
        }
        out
    }
}
