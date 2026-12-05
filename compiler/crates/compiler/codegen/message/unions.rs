//! Writing and reading unions. The tag is a leaf in the head: `variant_tag` of the variant, with 0
//! for the nil of an optional union. The variant's own fields follow as a tail.

use std::ops::Range;

use super::HeadCheck;
use super::read::{ReadContext, Reader};
use super::write::{Context, WriteLocals, Writer, local_number};
use crate::codegen::declarations::{compares_names_in_turn, index_table_name};
use crate::layout::{NodeId, Tail};
use crate::luau::{Block, Branch, Name, Stmt, assign, local, when};
use crate::schema::{RESULT_OK, UNION_TAG, UnionId};

/// The tag of the variant at `position` in the union: its position, from 1 in an optional union,
/// whose 0 is nil.
pub(super) fn variant_tag(optional: bool, position: usize) -> u32 {
    u32::from(optional) + position as u32
}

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
                // A reply's result has two variants, Ok and one other.
                let ok = declared.variants.iter().position(|variant| variant.name == RESULT_OK);
                let ok = ok.expect("a reply's result has an Ok variant") as u32;
                let tag_value = ast.if_else(ast.fixed("Success"), ast.number(ok), ast.number(1 - ok));
                out.push(local_number(locals.leaves[tag.index()], tag_value));
                continue;
            }
            let value = locals.unions[index].expect("a union tail has a union local");
            out.push(local(value, ast.cast(emitter.read(path), "any")));
            let message = format!(
                "Courier: {} names a variant that union {} does not have",
                self.place(context, path),
                declared.name
            );
            if emitter.layout.leaf(node, tag).is_constant() {
                let kind = ast.field(ast.name(value), UNION_TAG);
                let name = declared.variants[0].name.to_string();
                out.push(when(ast.ne(kind, ast.string(name)), vec![self.fail(message)]));
                continue;
            }
            let tag_value = if !compares_names_in_turn(declared.variants.len()) {
                let key = ast.field(ast.name(value), UNION_TAG);
                let position = self.look_up(index_table_name(ast, &declared.name), key, u32::from(optional), message);
                if optional {
                    ast.if_else(ast.eq(emitter.read(path), ast.nil()), ast.number(0), position)
                } else {
                    position
                }
            } else {
                let variant_name = emitter.temp('K');
                let field = ast.field(ast.name(value), UNION_TAG);
                let read =
                    if optional { ast.if_else(ast.eq(ast.name(value), ast.nil()), ast.nil(), field) } else { field };
                out.push(local(variant_name, read));
                let names: Vec<&str> = declared.variants.iter().map(|variant| variant.name.as_ref()).collect();
                let chain = self.chain(&names, ast.name(variant_name), u32::from(optional), message);
                if optional {
                    ast.if_else(ast.eq(ast.name(variant_name), ast.nil()), ast.number(0), chain)
                } else {
                    chain
                }
            };
            out.push(local_number(locals.leaves[tag.index()], tag_value));
        }
        out
    }

    /// `if tag == 1 then <variant 1> elseif ...`, for the variants `write` writes anything for.
    /// `tag` is `None` for a union of one variant, whose tag is constant: that variant is written
    /// alone. Returns `None` when no variant has anything to write.
    pub(super) fn write_variants(
        &self,
        tag: Option<Name<'a>>,
        variants: &Range<u32>,
        optional: bool,
        mut write: impl FnMut(NodeId) -> Block<'a>,
    ) -> Option<Stmt<'a>> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let Some(tag) = tag else {
            let statements = write(emitter.layout.variant_nodes(variants)[0]);
            let nothing = statements.iter().all(|statement| matches!(statement, Stmt::Slot(_)));
            return (!nothing).then_some(Stmt::Do(statements));
        };
        let mut branches = Vec::new();
        for (position, variant) in emitter.layout.variant_nodes(variants).iter().enumerate() {
            let statements = write(*variant);
            // A variant with no fields leaves only its scope's slot.
            if !statements.iter().all(|statement| matches!(statement, Stmt::Slot(_))) {
                let condition = ast.eq(ast.name(tag), ast.number(variant_tag(optional, position)));
                branches.push(Branch { condition, body: statements });
            }
        }
        if branches.is_empty() {
            return None;
        }
        Some(Stmt::If { branches, otherwise: None })
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads the variant the tag names into the local `value`. `tag` is `None` for a union of one
    /// variant, whose tag is constant: that variant is read alone.
    pub(super) fn read_union(
        &self,
        context: ReadContext<'a>,
        union: UnionId,
        tag: Option<Name<'a>>,
        variants: &Range<u32>,
        optional: bool,
        value: Name<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let declared = emitter.schema.union(union);
        let nodes = emitter.layout.variant_nodes(variants);
        let Some(tag) = tag else {
            let mut body = Vec::new();
            let name = Some(&*declared.variants[0].name);
            let read = self.node_read(context, nodes[0], HeadCheck::Needed, name, &mut body);
            body.push(assign(ast.name(value), read));
            return vec![local(value, ast.cast(ast.nil(), "any")), Stmt::Do(body)];
        };
        let mut branches = Vec::new();
        for (position, (node, variant)) in nodes.iter().zip(&declared.variants).enumerate() {
            let mut body = Vec::new();
            let read = self.node_read(context, *node, HeadCheck::Needed, Some(&variant.name), &mut body);
            body.push(assign(ast.name(value), read));
            let condition = ast.eq(ast.name(tag), ast.number(variant_tag(optional, position)));
            branches.push(Branch { condition, body });
        }
        vec![local(value, ast.cast(ast.nil(), "any")), Stmt::If { branches, otherwise: None }]
    }
}
