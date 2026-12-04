//! Writing and reading unions. The tag is a leaf in the head: the variant's index, from 1 if the
//! union is optional, with 0 for nil. The variant's own fields follow as a tail.

use std::ops::Range;

use super::HeadCheck;
use super::read::{ReadContext, Reader};
use super::write::{Context, WriteLocals, Writer, number};
use crate::codegen::declarations::{index_table_name, is_matched_in_turn};
use crate::layout::{NodeId, Tail};
use crate::luau::{Block, Branch, Name, Stmt, assign, local};
use crate::schema::{RESULT_OK, UNION_TAG, UnionId};

impl<'a> Writer<'_, '_, 'a> {
    /// Each union's tag, in its leaf's local, and the union cast to `any` to read its fields.
    pub(super) fn union_tags(&self, node: NodeId, locals: &WriteLocals<'a>, context: Context) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let mut out = Vec::new();
        for (index, tail) in emitter.layout.tails(node).iter().enumerate() {
            let Tail::Union { path, union, tag, optional, .. } = *tail else { continue };
            let declared = emitter.schema.union(union);
            if self.reply == Some(path) {
                // A reply's result, which the writer takes as Success and the values.
                let ok = declared.variants.iter().position(|variant| variant.name == RESULT_OK);
                let ok = ok.expect("a reply's result has an Ok variant") as u32;
                let tag_value = ast.if_else(ast.fixed("Success"), ast.number(ok), ast.number(1 - ok));
                out.push(number(locals.leaves[tag.index()], tag_value));
                continue;
            }
            let value = locals.unions[index].expect("a union tail has a union local");
            out.push(local(value, ast.cast(emitter.read(path), "any")));
            let message = format!(
                "Courier: {} names a variant that union {} does not have",
                self.place(context, path),
                declared.name
            );
            let tag_value = if !is_matched_in_turn(declared.variants.len()) {
                let key = ast.field(ast.name(value), UNION_TAG);
                let position = self.look_up(index_table_name(ast, &declared.name), key, u32::from(optional), message);
                if optional {
                    ast.if_else(ast.eq(emitter.read(path), ast.nil()), ast.number(0), position)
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
                let chain = self.chain(&names, ast.name(kind), u32::from(optional), message);
                if optional { ast.if_else(ast.eq(ast.name(kind), ast.nil()), ast.number(0), chain) } else { chain }
            };
            out.push(number(locals.leaves[tag.index()], tag_value));
        }
        out
    }

    /// `if tag == 1 then <variant 1> elseif ...`, for the variants `write` writes anything for.
    /// Returns `None` when no variant has anything to write.
    pub(super) fn write_variants(
        &self,
        tag: Name<'a>,
        variants: &Range<u32>,
        optional: bool,
        mut write: impl FnMut(NodeId) -> Block<'a>,
    ) -> Option<Stmt<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let first = u32::from(optional);
        let mut branches = Vec::new();
        for (position, variant) in emitter.layout.variant_nodes(variants).iter().enumerate() {
            let statements = write(*variant);
            // A variant with no fields leaves only its scope's slot.
            if !statements.iter().all(|statement| matches!(statement, Stmt::Slot(_))) {
                let condition = ast.eq(ast.name(tag), ast.number(first + position as u32));
                branches.push(Branch { condition, body: statements });
            }
        }
        (!branches.is_empty()).then_some(Stmt::If { branches, otherwise: None })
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
        let nodes = emitter.layout.variant_nodes(variants);
        let mut branches = Vec::new();
        for (position, (node, variant)) in nodes.iter().zip(&declared.variants).enumerate() {
            let mut body = Vec::new();
            let read = self.node_read(context, *node, HeadCheck::Needed, Some(&variant.name), &mut body);
            body.push(assign(ast.name(value), read));
            let condition = ast.eq(ast.name(tag), ast.number(first + position as u32));
            branches.push(Branch { condition, body });
        }
        vec![local(value, ast.cast(ast.nil(), "any")), Stmt::If { branches, otherwise: None }]
    }
}
