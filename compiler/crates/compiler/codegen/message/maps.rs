//! Maps: a count, then each entry's key and value one after another, in the order `next`
//! gives them.

use super::BITS_PAST_CURSOR;
use super::HeadCheck;
use super::read::{ReadContext, ReadLocals, Reader};
use super::write::{Context, Writer};
use crate::codegen::emitter::Base;
use crate::codegen::pieces::Piece;
use crate::layout::{Count, Leaf, NodeId, PathId};
use crate::luau::builtins::{BAND, COUNTLZ, MIN, READU32, RSHIFT, TABLE_CLONE};
use crate::luau::{Block, ExprId, Name, Stmt, TableStyle, assign, increase, local, when};

/// A new map is cloned from a template already sized for its count, so it does not grow as
/// entries arrive. Templates go up to `2 ^ MAP_POWER` entries, each made when a map first
/// needs it: all of them are 65 KB.
const MAP_POWER: u32 = 10;

fn ceil_log2(value: u32) -> u32 {
    32 - (value - 1).leading_zeros()
}

/// The largest template a map with this count uses, as a power of two; 0 for none.
fn map_power(count: Count) -> u32 {
    match count.max() {
        Some(max) if max <= 1 => 0,
        Some(max) => ceil_log2(max).min(MAP_POWER),
        None => MAP_POWER,
    }
}

impl<'a> Writer<'_, '_, 'a> {
    /// Counts a map's entries into `count_local` (a new local if the count is not sent) and
    /// checks the count against the schema.
    pub(super) fn map_count(
        &self,
        path: PathId,
        count: Count,
        count_local: Option<Name<'a>>,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let total = count_local.unwrap_or_else(|| emitter.temp('C'));
        let (min, max) = match count {
            Count::Fixed(fixed) => (fixed, Some(fixed)),
            Count::Head { min, max, .. } => (min, Some(max)),
            Count::Coded { .. } => (0, None),
        };
        let mut out = vec![
            Stmt::Local(total, Some("number".into()), Some(ast.number(0))),
            Stmt::ForIn(
                vec![Name::Fixed("_")],
                vec![ast.fixed("next"), emitter.read(path)],
                vec![increase(ast.name(total), ast.number(1))],
            ),
        ];
        if min > 0 {
            out.push(self.too_short(context, ast.name(total), min, path, "entries"));
        }
        if let Some(max) = max {
            let message =
                format!("Courier: {} has more entries than its schema maximum of {max}", self.place(context, path));
            out.push(when(ast.gt(ast.name(total), ast.number(max)), vec![self.fail(message)]));
        }
        out
    }

    pub(super) fn write_map(
        &self,
        path: PathId,
        key: NodeId,
        value: NodeId,
        total: ExprId,
        context: Context,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let (key_local, value_local) = (emitter.temp('K'), emitter.temp('X'));
        emitter.bind(emitter.layout.node(key).base, Base::Local(key_local));
        emitter.bind(emitter.layout.node(value).base, Base::Local(value_local));
        let iterable = vec![ast.fixed("next"), ast.cast(emitter.read(path), "any")];
        let key_prefix = self.inner_prefix(context, path, "[key].");
        let value_prefix = self.inner_prefix(context, path, "[value].");
        let key_context = Context { prefix: &key_prefix, ..context };
        let value_context = Context { prefix: &value_prefix, ..context };
        if self.packs_with_strings(&[key, value]) {
            let entries = [(key, key_context), (value, value_context)];
            return self.write_packed_with_strings(&entries, total, None, |body| {
                Stmt::ForIn(vec![key_local, value_local], iterable, body)
            });
        }
        let mut body = self.write_node(key, key_context, HeadCheck::Needed);
        body.extend(self.write_node(value, value_context, HeadCheck::Needed));
        vec![Stmt::ForIn(vec![key_local, value_local], iterable, body)]
    }
}

/// Entries whose heads were hoisted and checked together need no check of their own.
fn head_check(head_end: Option<Name>) -> HeadCheck {
    if head_end.is_some() { HeadCheck::Done } else { HeadCheck::Needed }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Reads a map into the local `map`.
    pub(super) fn read_map(
        &self,
        context: ReadContext<'a>,
        count: Count,
        (key, value): (NodeId, NodeId),
        total: ExprId,
        map: Name<'a>,
        out: &mut Block<'a>,
    ) {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let entry_bits = emitter.layout.node(key).min_bits + emitter.layout.node(value).min_bits;
        out.push(when(ast.gt(ast.mul(total, ast.number(entry_bits)), self.room()), vec![self.refuse()]));
        let validated = self.validatable(&[key, value]);
        let create = || local(map, ast.cast(self.map_table(count, total), "any"));
        if !validated {
            out.push(create());
        }
        let head_end = self.hoist_heads(&[key, value], total, out);
        if validated {
            let end = head_end.expect("a validated map's heads are hoisted");
            self.validate(context, &[key, value], total, end, out);
            out.push(create());
        }
        let entry = ReadContext { head_end: head_end.or(context.head_end), checked: validated, ..context };
        let mut body = Vec::new();
        let key_local = emitter.temp('K');
        let paired = if head_end.is_some() { self.read_pair(entry, key, value, &mut body) } else { None };
        let read_value = match paired {
            Some((read_key, read_value)) => {
                body.push(local(key_local, read_key));
                read_value
            }
            None => {
                let read_key = self.node_read(entry, key, head_check(head_end), None, &mut body);
                body.push(local(key_local, read_key));
                self.node_read(entry, value, head_check(head_end), None, &mut body)
            }
        };
        let target = ast.index(ast.name(map), ast.name(key_local));
        if self.is_bare_instance(value) {
            // An instance that did not arrive leaves no entry.
            body.push(when(read_value, vec![assign(target, read_value)]));
        } else {
            body.push(assign(target, read_value));
        }
        out.push(Stmt::For(emitter.temp('I'), ast.number(1), total, body));
    }

    /// The new table a map is read into.
    fn map_table(&self, count: Count, total: ExprId) -> ExprId {
        let ast = self.emitter.ast;
        let power = map_power(count);
        if power == 0 {
            return ast.table([], TableStyle::OneLine);
        }
        let template =
            |index: ExprId| ast.invoke(TABLE_CLONE, [ast.index(self.emitter.piece(Piece::MapTemplates), index)]);
        if let Count::Fixed(fixed) = count {
            return template(ast.number(power.min(ceil_log2(fixed))));
        }
        // `32 - countlz(total - 1)` is the power of two at or above `total`.
        let mut index = ast.sub(ast.number(32), ast.invoke(COUNTLZ, [ast.sub(total, ast.number(1))]));
        if count.max().is_none_or(|max| max > 1 << power) {
            index = ast.invoke(MIN, [index, ast.number(power)]);
        }
        ast.if_else(ast.gt(total, ast.number(1)), template(index), ast.table([], TableStyle::OneLine))
    }

    /// Reads a small entry, key and value side by side, from one shifted word. None when the
    /// entry is too wide for one word, or has groups or values kept outside the head.
    fn read_pair(
        &self,
        context: ReadContext<'a>,
        key: NodeId,
        value: NodeId,
        out: &mut Block<'a>,
    ) -> Option<(ExprId, ExprId)> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let key_bits = emitter.layout.node(key).bits;
        let bits = key_bits + emitter.layout.node(value).bits;
        let plain = |node: NodeId| {
            emitter.layout.groups(node).is_empty() && emitter.layout.leaves(node).iter().all(|leaf| leaf.is_placed())
        };
        if bits == 0 || bits > BITS_PAST_CURSOR || !plain(key) || !plain(value) {
            return None;
        }
        let (key_locals, value_locals) = (ReadLocals::new(emitter, key), ReadLocals::new(emitter, value));
        let pairs = |node: NodeId, locals: &ReadLocals<'a>| {
            emitter.layout.leaves(node).iter().copied().zip(locals.leaves.clone()).collect::<Vec<_>>()
        };
        let (key_leaves, value_leaves) = (pairs(key, &key_locals), pairs(value, &value_locals));
        let declared = key_leaves.iter().chain(&value_leaves).map(|(leaf, name)| (*name, self.leaf_type(leaf)));
        out.push(Stmt::Declare(declared.collect()));
        let first_word =
            ast.invoke(RSHIFT, [ast.invoke(READU32, [self.source(), ast.fixed("Byte")]), ast.fixed("Shift")]);
        let mut body = vec![
            local(Name::Fixed("Byte"), self.cursor_byte()),
            local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])),
            local(Name::Temp('W', 0), first_word),
        ];
        for (leaf, name) in key_leaves {
            body.extend(self.leaf_assign(context, &leaf, name));
        }
        for (leaf, name) in value_leaves {
            // The value's leaves sit above the key's in the word.
            let shifted = Leaf { position: leaf.position + key_bits, ..leaf };
            body.extend(self.leaf_assign(context, &shifted, name));
        }
        out.push(Stmt::Do(body));
        out.push(increase(self.cursor(), ast.number(bits)));
        self.read_tails(context, key, &key_locals, out);
        self.read_tails(context, value, &value_locals, out);
        let shape = |node: NodeId, locals: &ReadLocals<'a>| {
            let leaves = self.names(&locals.leaves);
            let tails = self.names(&locals.tails);
            self.shape_value(emitter.layout.node(node).shape, &leaves, &tails, &[], None)
        };
        Some((shape(key, &key_locals), shape(value, &value_locals)))
    }
}
