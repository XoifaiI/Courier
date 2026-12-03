//! Unions. The tag is a leaf in the head: the variant's index, from 1 if the union is
//! optional, with 0 for nil. The variant's own fields follow as a tail.

use super::HeadCheck;
use std::ops::Range;

use super::read::{ReadContext, Reader};
use super::values::MAX_CHAIN;
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::emitter::Base;
use crate::codegen::luau_types::union_index_table;
use crate::layout::{NodeId, Tail};
use crate::luau::{Block, Name, Stmt, assign, local};
use crate::schema::{UNION_TAG, UnionId};

impl<'a> Writer<'_, '_, 'a> {
    /// Each union's tag, in its leaf's local, and the union cast to `any` to read its fields.
    pub(super) fn union_tags(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            let Tail::Union { path, union, tag, optional, .. } = *tail else { continue };
            let value = locals.unions[index].expect("a union tail has a union local");
            out.push(local(value, ast.cast(emitter.read(path), "any")));
            let declared = emitter.schema.union(union);
            let tag_value = if declared.variants.len() > MAX_CHAIN {
                let table = ast.name(ast.symbol(union_index_table(declared)));
                let position = ast.index(table, ast.field(ast.name(value), UNION_TAG));
                if optional {
                    let missing = ast.eq(emitter.read(path), ast.nil());
                    ast.if_else(missing, ast.number(0), ast.add(position, ast.number(1)))
                } else {
                    position
                }
            } else {
                let kind = emitter.temp('K');
                let field = ast.field(ast.name(value), UNION_TAG);
                let read =
                    if optional { ast.if_else(ast.eq(ast.name(value), ast.nil()), ast.nil(), field) } else { field };
                out.push(local(kind, read));
                let names: Vec<&str> = declared.variants.iter().map(|variant| variant.name.as_ref()).collect();
                let message = format!(
                    "Courier: {} names a variant that union {} does not have",
                    self.place(context, path),
                    declared.name
                );
                let chain = self.chain(&names, ast.name(kind), u32::from(optional), message);
                if optional { ast.if_else(ast.eq(ast.name(kind), ast.nil()), ast.number(0), chain) } else { chain }
            };
            out.push(number(locals.leaves[tag.0 as usize], tag_value));
        }
        out
    }

    /// `if tag == 1 then <variant 1> elseif ...`, for the variants `write` writes anything for.
    pub(super) fn write_variants(
        &self,
        tag: Name<'a>,
        variants: &Range<u32>,
        optional: bool,
        value: Name<'a>,
        mut write: impl FnMut(NodeId) -> Block<'a>,
    ) -> Option<Stmt<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let first = u32::from(optional);
        let mut branches = Vec::new();
        for (position, variant) in emitter.layout.variant_nodes(variants).iter().enumerate() {
            emitter.bind(emitter.layout.node(*variant).base, Base::Local(value));
            let statements = write(*variant);
            // A variant with no fields leaves only its scope's slot.
            if !statements.iter().all(|statement| matches!(statement, Stmt::Slot(_))) {
                let test = ast.eq(ast.name(tag), ast.number(first + position as u32));
                branches.push((test, statements));
            }
        }
        (!branches.is_empty()).then_some(Stmt::If(branches, None))
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads the variant the tag names into the local `value`.
    pub(super) fn read_union(
        &self,
        context: ReadContext<'a>,
        union: UnionId,
        tag: Name<'a>,
        variants: &Range<u32>,
        optional: bool,
        value: Name<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let first = u32::from(optional);
        let declared = emitter.schema.union(union);
        let branches = emitter
            .layout
            .variant_nodes(variants)
            .iter()
            .zip(&declared.variants)
            .enumerate()
            .map(|(position, (variant, declared))| {
                let mut body = Vec::new();
                let read = self.node_read(context, *variant, HeadCheck::Needed, Some(&declared.name), &mut body);
                body.push(assign(ast.name(value), read));
                (ast.eq(ast.name(tag), ast.number(first + position as u32)), body)
            })
            .collect();
        vec![local(value, ast.cast(ast.nil(), "any")), Stmt::If(branches, None)]
    }
}
