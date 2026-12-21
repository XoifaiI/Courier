//! Reading a whole frame: a channel's frame reader (`ChannelNames::reader`) copies the frame into a
//! padded scratch buffer and loops over its messages, reading each event id and calling the
//! event's reader. A small event with no tails, or only aligned floats, is read inline in the
//! loop. A reader knows only its own channel's ids, so a frame sent over the other remote
//! (reliable or unreliable) cannot deliver its events.
//!
//! A refused message stops the loop: the function returns false and no later message of the
//! frame is read.

use std::ops::Range;

use super::aligned::{aligned_cursor, aligned_run, is_sized, past_aligned, run_bits};
use super::groups::GroupReads;
use super::head::FirstWord;
use super::read::{ReadContext, Reader, reader_name};
use super::segments::is_wide;
use super::values::{Limit, limits_test};
use super::whole::{DirectLeaf, axis_of, vector_at, vector_read};
use super::write::local_number;
use crate::codegen::declarations::handler_names;
use crate::codegen::emitter::WordLocal;
use crate::codegen::luau_types::sender_type;
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::{Piece, read_pad};
use crate::layout::{BatchLayout, Channel, Encoding, EventLayout, IdCode, LeafKind, LeafSlot, Remote, mask};
use crate::luau::builtins::{
    BAND, BUFFER_COPY, BUFFER_CREATE, BUFFER_FILL, BUFFER_LEN, MAX, READF64, READU8, READU16, READU32, RSHIFT,
    TABLE_CLONE, WRITEF64, WRITEU8, WRITEU16, WRITEU32,
};
use crate::luau::{
    BinOp, Block, Branch, CallStyle, Compile, Entry, ExprId, Function, Name, Stmt, TableStyle, TypedName, assign,
    increase, local, typed_local, when, when_else,
};
use crate::schema::{DEFAULT_WEIGHT, Role, Side};

#[derive(Clone, Copy)]
enum DeltaRollback {
    None,
    RestorePrev,
}

#[derive(Clone, Copy)]
enum TagAction<'c> {
    Single(&'c EventLayout),
    Batch(&'c EventLayout, &'c BatchLayout),
}

/// The largest `READ_PAD` written as zero words rather than with `buffer.fill`.
///
/// Measured in Studio native: 24B `writef64` stores ran in 3.8 ms vs 6.7 ms with `buffer.fill`
/// (42% faster on every frame for both server and client).
const MAX_STRAIGHT_PAD: u32 = 64;

pub(crate) struct ChannelNames {
    pub reader: &'static str,
    pub ids: &'static str,
}

impl ChannelNames {
    pub(crate) fn of(channel: &Channel) -> ChannelNames {
        let (reader, ids) = match (channel.from, channel.remote) {
            (Side::Client, Remote::Reliable) => ("ReadReliableOnServer", "RELIABLE_ON_SERVER_IDS"),
            (Side::Client, Remote::Unreliable) => ("ReadUnreliableOnServer", "UNRELIABLE_ON_SERVER_IDS"),
            (Side::Server, Remote::Reliable) => ("ReadReliableOnClient", "RELIABLE_ON_CLIENT_IDS"),
            (Side::Server, Remote::Unreliable) => ("ReadUnreliableOnClient", "UNRELIABLE_ON_CLIENT_IDS"),
        };
        ChannelNames { reader, ids }
    }
}

/// The runtime function that delivers a message of `values` values: its local in the module and
/// its name in the runtime. Each count of up to three values has its own function, which takes
/// them as named parameters rather than `Deliver`'s varargs.
///
/// Measured: 13 ns a message less natively, 16 interpreted.
pub(crate) fn deliver_function(values: usize) -> (&'static str, &'static str) {
    match values {
        1 => ("DELIVER1", "Deliver1"),
        2 => ("DELIVER2", "Deliver2"),
        3 => ("DELIVER3", "Deliver3"),
        _ => ("DELIVER", "Deliver"),
    }
}

impl<'a> Reader<'_, '_, 'a> {
    fn reader_callee(&self, event: &EventLayout) -> ExprId {
        let ast = self.emitter.ast;
        let name: &'a str = &self.emitter.schema.events[event.event].name;
        match self.storage {
            Storage::Tables => ast.field(ast.fixed("READERS"), name),
            Storage::Locals => ast.name(reader_name(self.emitter, event)),
        }
    }

    fn refuse_in_loop(&self) -> Block<'a> {
        vec![assign(self.emitter.ast.fixed("Valid"), self.emitter.ast.boolean(false)), Stmt::Break]
    }

    /// Server readers stage deliveries until EOF validates cleanly so malformed frames leak
    /// zero callbacks and never leave partial `@delta` mutations behind.
    pub(super) fn is_atomic(&self) -> bool {
        self.from == Side::Client
    }

    fn stage_call(&self, callee: ExprId, args: Vec<ExprId>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let slot = emitter.temp('N');
        let mut out = vec![
            local(slot, ast.add(emitter.piece(Piece::StagedCount), ast.number(1))),
            assign(emitter.piece(Piece::StagedCount), ast.name(slot)),
            assign(ast.index(emitter.piece(Piece::StagedFns), ast.name(slot)), callee),
            assign(ast.index(emitter.piece(Piece::StagedArities), ast.name(slot)), ast.number(args.len() as f64)),
        ];
        if args.len() == 1 {
            let at = emitter.temp('K');
            out.push(local(at, ast.add(emitter.piece(Piece::StagedArgCount), ast.number(1))));
            out.push(assign(emitter.piece(Piece::StagedArgCount), ast.name(at)));
            out.push(assign(ast.index(emitter.piece(Piece::StagedArgs), ast.name(at)), args[0]));
        } else if !args.is_empty() {
            let base = emitter.temp('K');
            out.push(local(base, emitter.piece(Piece::StagedArgCount)));
            for (offset, arg) in args.iter().enumerate() {
                let at = ast.add(ast.name(base), ast.number((offset + 1) as f64));
                out.push(assign(ast.index(emitter.piece(Piece::StagedArgs), at), *arg));
            }
            out.push(assign(
                emitter.piece(Piece::StagedArgCount),
                ast.add(ast.name(base), ast.number(args.len() as f64)),
            ));
        }
        out
    }

    pub(super) fn deliver(&self, event: &EventLayout, values: Vec<ExprId>, style: CallStyle) -> Block<'a> {
        if self.is_atomic() { self.deliver_atomic(event, values) } else { self.deliver_direct(event, values, style) }
    }

    fn deliver_atomic(&self, event: &EventLayout, values: Vec<ExprId>) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let name: &'a str = &emitter.schema.events[event.event].name;
        let handler = || ast.field(ast.fixed(handler_names(self.from).table), name);
        let record = || ast.field(ast.fixed("EVENTS"), name);
        let peer = || ast.fixed("Sender");
        match (self.mode, event.role) {
            (Mode::Serializer, _) => vec![
                local(Name::Fixed("Handler"), handler()),
                when(ast.fixed("Handler"), self.stage_call(ast.fixed("Handler"), values)),
            ],
            (Mode::Api, Role::Message) => {
                let declared = &emitter.schema.events[event.event];
                assert_eq!(
                    values.len(),
                    declared.fields.len(),
                    "a message delivers one value per field, as the API binds"
                );
                let unhandled = self.stage_call(ast.fixed("UNHANDLED"), vec![ast.string(name)]);
                if declared.sync {
                    let mut direct_args = Vec::with_capacity(values.len() + 1);
                    direct_args.push(peer());
                    direct_args.extend(values.iter().copied());
                    let direct = self.stage_call(ast.fixed("Handler"), direct_args);
                    let mut mw_args = Vec::with_capacity(values.len() + 3);
                    mw_args.extend([ast.fixed("Record"), ast.fixed("Handler"), peer()]);
                    mw_args.extend(values);
                    let through_mw = self.stage_call(ast.field(ast.fixed("Record"), "HandleMessage"), mw_args);
                    let dispatch = vec![
                        local(Name::Fixed("Record"), record()),
                        when_else(ast.fixed("Record"), through_mw, direct),
                    ];
                    return vec![
                        local(Name::Fixed("Handler"), handler()),
                        when_else(ast.fixed("Handler"), dispatch, unhandled),
                    ];
                }
                let (function, _) = deliver_function(values.len());
                let mut arguments = vec![record(), ast.fixed("Handler"), peer()];
                arguments.extend(values);
                let deliver = self.stage_call(ast.fixed(function), arguments);
                vec![local(Name::Fixed("Handler"), handler()), when_else(ast.fixed("Handler"), deliver, unhandled)]
            }
            (Mode::Api, Role::Request(_)) => {
                let mut arguments = vec![ast.fixed("Record"), handler(), peer()];
                arguments.extend(values);
                let mut out = vec![local(Name::Fixed("Record"), record())];
                out.extend(self.stage_call(ast.field(ast.fixed("Record"), "HandleInvoke"), arguments));
                out
            }
            (Mode::Api, Role::Reply(_)) => {
                let mut arguments = vec![peer()];
                arguments.extend(values);
                self.stage_call(ast.fixed("COMPLETE"), arguments)
            }
        }
    }

    fn deliver_direct(&self, event: &EventLayout, values: Vec<ExprId>, style: CallStyle) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let name: &'a str = &emitter.schema.events[event.event].name;
        let handler = || ast.field(ast.fixed(handler_names(self.from).table), name);
        let record = || ast.field(ast.fixed("EVENTS"), name);
        let peer = || ast.nil();
        match (self.mode, event.role) {
            (Mode::Serializer, _) => vec![
                local(Name::Fixed("Handler"), handler()),
                when(ast.fixed("Handler"), vec![ast.call_statement(ast.call(ast.fixed("Handler"), values), style)]),
            ],
            // `@sync` skips coroutine dispatch when no middleware record exists on the event.
            (Mode::Api, Role::Message) => {
                let declared = &emitter.schema.events[event.event];
                assert_eq!(
                    values.len(),
                    declared.fields.len(),
                    "a message delivers one value per field, as the API binds"
                );
                let unhandled = ast.call_statement(ast.invoke("UNHANDLED", [ast.string(name)]), CallStyle::OneLine);
                if declared.sync {
                    let direct = ast.call_statement(ast.call(ast.fixed("Handler"), values.clone()), style);
                    let mut mw_args = vec![ast.fixed("Handler"), peer()];
                    mw_args.extend(values);
                    let through_mw =
                        ast.call_statement(ast.method(ast.fixed("Record"), "HandleMessage", mw_args), style);
                    let dispatch = vec![
                        local(Name::Fixed("Record"), record()),
                        when_else(ast.fixed("Record"), vec![through_mw], vec![direct]),
                    ];
                    return vec![
                        local(Name::Fixed("Handler"), handler()),
                        when_else(ast.fixed("Handler"), dispatch, vec![unhandled]),
                    ];
                }
                let (function, _) = deliver_function(values.len());
                let mut arguments = vec![record(), ast.fixed("Handler"), peer()];
                arguments.extend(values);
                let deliver = ast.call_statement(ast.invoke(function, arguments), style);
                vec![
                    local(Name::Fixed("Handler"), handler()),
                    when_else(ast.fixed("Handler"), vec![deliver], vec![unhandled]),
                ]
            }
            (Mode::Api, Role::Request(_)) => {
                let mut arguments = vec![handler(), peer()];
                arguments.extend(values);
                vec![ast.call_statement(ast.method(record(), "HandleInvoke", arguments), style)]
            }
            (Mode::Api, Role::Reply(_)) => {
                let mut arguments = vec![peer()];
                arguments.extend(values);
                vec![ast.call_statement(ast.invoke("COMPLETE", arguments), style)]
            }
        }
    }

    /// Whether an event is read inline in the frame loop: it has no tails, or only aligned
    /// floats, and its head is not split into segments (`is_wide`). Every such event is inline,
    /// however many, and a head of many words short of being wide stays inline.
    ///
    /// Measured: reading Bench's 7-word Input with a reader of its own took 156 to 168 ns a
    /// message, and KitchenSink's 35-field WideEvent was no faster out of line. A frame of 20
    /// small events in turn read 23 to 31% slower with only the 8 heaviest inline.
    fn is_inline(&self, event: &EventLayout) -> bool {
        let layout = self.emitter.layout;
        (layout.tails(event.node).is_empty() || is_sized(layout, event.node)) && !is_wide(layout, event.node)
    }

    /// Reads a small event in the loop, its id and head in the words the loop already read,
    /// then its aligned floats if it has them. `room_checked`: the loop's condition already
    /// checked the head fits, as it does for a channel's lone event when no ids are sent.
    fn read_inline(&self, event: &EventLayout, room_checked: bool) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let context = ReadContext::default();
        let node = event.node;
        let bits = emitter.layout.node(node).bits;
        let mut out = Vec::new();
        // The aligned floats' room check covers the head before them.
        let aligned = aligned_run(emitter.layout, node, 0);
        let start = emitter.temp('S');
        if !aligned.is_empty() {
            out.push(local(start, aligned_cursor(ast, bits)));
            let end = ast.add(ast.name(start), ast.number(run_bits(emitter.layout, &aligned)));
            out.push(when(ast.gt(end, self.bit_limit()), self.refuse_in_loop()));
        } else if !room_checked {
            out.push(when(ast.gt(ast.add(self.cursor(), ast.number(bits)), self.bit_limit()), self.refuse_in_loop()));
        }
        out.extend(self.load_head(context, node, FirstWord::Loaded));
        let leaves = emitter.layout.leaves(node);
        let extract = |slot: LeafSlot| self.extract(context, &leaves[slot.index()]);
        let GroupReads { statements: reads, digits, limits: group_limits } =
            self.group_reads(node, extract, false, None);
        let mut values = Vec::new();
        let mut checks = Vec::new();
        let mut limits = Vec::new();
        for (leaf, digit) in leaves.iter().zip(digits) {
            if let Some(digit) = digit {
                values.push(self.leaf_value(context, leaf, digit));
                continue;
            }
            if matches!(leaf.kind, LeafKind::Group { .. }) {
                // A group's own leaves are read through its members.
                values.push(ast.nil());
                continue;
            }
            if leaf.is_flag() {
                values.push(self.flag_value(leaf));
                continue;
            }
            if matches!(leaf.kind, LeafKind::Value(Encoding::F64 { high: true })) {
                let low = *values.last().expect("a double's low word comes first");
                let high = emitter.temp('V');
                checks.push(local(high, self.extract(context, leaf)));
                values.push(self.emitter.call(Piece::BitsToFloat64, [low, ast.name(high)]));
                continue;
            }
            if !self.checks_values() {
                values.push(self.leaf_value(context, leaf, self.extract(context, leaf)));
                continue;
            }
            match leaf.check_max() {
                Some(max) => {
                    let stored = emitter.temp('V');
                    limits.push(Limit { stored, max });
                    checks.push(local(stored, self.extract(context, leaf)));
                    values.push(self.leaf_value(context, leaf, ast.name(stored)));
                }
                None => values.push(self.leaf_value(context, leaf, self.extract(context, leaf))),
            }
        }
        limits.extend(group_limits);
        out.extend(checks);
        out.extend(reads);
        if let Some(test) = limits_test(ast, &limits) {
            out.push(when(test, self.refuse_in_loop()));
        }
        let mut tails = Vec::new();
        if !aligned.is_empty() {
            let reads = self.read_aligned(&aligned, start);
            out.extend(reads.statements);
            tails = reads.values;
        }
        let mut arguments = self.field_values(node, &values, &tails, &[]);
        let fields = &emitter.schema.events[event.event].fields;
        out.extend(self.refuse_failed_checks(fields, &mut arguments, &|| self.refuse_in_loop()));
        out.extend(self.deliver(event, arguments, CallStyle::ArgumentPerLine));
        out.push(if aligned.is_empty() {
            increase(self.cursor(), ast.number(bits))
        } else {
            past_aligned(ast, start, run_bits(emitter.layout, &aligned))
        });
        out
    }

    fn read_event(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        if self.is_inline(event) {
            return self.read_inline(event, false);
        }
        let mut out = Vec::new();
        let mut arguments = vec![self.source(), self.cursor(), ast.fixed("ByteCursor")];
        if self.takes_first_word(event) {
            arguments.push(ast.name(WordLocal::Shifted.name(0)));
        }
        let mut targets = vec![self.cursor(), ast.fixed("ByteCursor")];
        if self.has_instances(event.node) {
            arguments.extend([ast.fixed("Instances"), ast.fixed("InstanceCursor")]);
            targets.push(ast.fixed("InstanceCursor"));
        }
        if self.from == Side::Client {
            arguments.push(ast.fixed("Sender"));
        }
        out.push(Stmt::Assign(targets, vec![ast.call(self.reader_callee(event), arguments)]));
        out.push(when(ast.lt(self.cursor(), ast.number(0)), self.refuse_in_loop()));
        out
    }

    /// Reads a wire-batched run of whole-byte items (`BatchLayout`), hoisting handler lookup and
    /// staging table references outside the per-item loop.
    fn read_batch(&self, event: &EventLayout, batch: &BatchLayout) -> Block<'a> {
        const BATCH_COUNT_K: u32 = 2;
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let batch_code = emitter.layout.batch_code(event).expect("a batch layout carries a channel code");
        let stride_bits = emitter.layout.node(batch.node).bits;
        let stride = stride_bits / 8;
        let name: &'a str = &emitter.schema.events[event.event].name;
        let declared = &emitter.schema.events[event.event];
        let leaves = emitter.layout.leaves(batch.node);
        let vectors = emitter.layout.byte_vectors(batch.node);
        let context = ReadContext::default();
        let has_checks = self.checks_values()
            && (leaves.iter().any(|leaf| leaf.check_max().is_some())
                || declared.fields.iter().any(|field| emitter.schema.is_checked(field)));

        let raw_count = emitter.temp('N');
        let count = emitter.temp('C');
        let start_byte = emitter.temp('S');
        let byte = emitter.temp('B');
        let item_var = emitter.temp('I');

        let mut item_decode = Vec::new();
        let mut values = Vec::with_capacity(leaves.len());
        let mut limits = Vec::new();
        for (slot, leaf) in leaves.iter().enumerate() {
            if matches!(axis_of(&vectors, slot), Some(1 | 2)) {
                values.push(ast.nil());
                continue;
            }
            let offset = leaf.position() / 8;
            let at = if offset == 0 { ast.name(byte) } else { ast.add(ast.name(byte), ast.number(offset)) };
            if let Some(vec) = vector_at(&vectors, slot) {
                let local_v = emitter.temp('V');
                item_decode.push(typed_local(local_v, "Vector3", ast.invoke(vector_read(vec), [self.source(), at])));
                values.push(ast.name(local_v));
                continue;
            }
            if matches!(leaf.kind, LeafKind::Value(Encoding::F64 { high: true })) {
                let low = *values.last().expect("f64 low word precedes high word");
                values.push(low);
                continue;
            }
            let direct = DirectLeaf::of(leaf)
                .and_then(DirectLeaf::call)
                .expect("a wire batch leaf maps to a direct buffer call");
            let read_expr = ast.invoke(direct.read(), [self.source(), at]);
            if self.checks_values()
                && let Some(max) = leaf.check_max()
            {
                let stored = emitter.temp('V');
                limits.push(Limit { stored, max });
                item_decode.push(local(stored, read_expr));
                values.push(self.leaf_value(context, leaf, ast.name(stored)));
            } else {
                values.push(self.leaf_value(context, leaf, read_expr));
            }
        }
        if let Some(test) = limits_test(ast, &limits) {
            item_decode.push(when(test, self.refuse_in_loop()));
        }
        let mut arguments = self.field_values(batch.node, &values, &[], &vectors);
        item_decode.extend(self.refuse_failed_checks(&declared.fields, &mut arguments, &|| self.refuse_in_loop()));

        let end_byte = emitter.temp('E');
        let end_byte_expr = ast.add(
            ast.name(start_byte),
            if stride == 1 { ast.name(count) } else { ast.mul(ast.name(count), ast.number(stride)) },
        );

        let mut out = vec![
            increase(self.cursor(), ast.number(batch_code.width)),
            local(raw_count, ast.number(0)),
            Stmt::Assign(
                vec![ast.name(raw_count), self.cursor()],
                vec![emitter.call(Piece::ReadCoded, [self.source(), self.cursor(), ast.number(BATCH_COUNT_K)])],
            ),
            when(
                ast.binary(
                    BinOp::Or,
                    ast.lt(ast.name(raw_count), ast.number(0)),
                    ast.gt(self.cursor(), self.bit_limit()),
                ),
                self.refuse_in_loop(),
            ),
            local(count, ast.add(ast.name(raw_count), ast.number(1))),
            local(start_byte, ast.floor_div(ast.add(self.cursor(), ast.number(7)), ast.number(8))),
            local(end_byte, end_byte_expr),
            when(ast.gt(ast.name(end_byte), ast.fixed("ByteCursor")), self.refuse_in_loop()),
        ];

        let handler_expr = ast.field(ast.fixed(handler_names(self.from).table), name);
        if self.mode == Mode::Serializer {
            out.push(local(Name::Fixed("Handler"), handler_expr));
            if self.is_atomic() {
                let fns = emitter.temp('F');
                let arities = emitter.temp('R');
                let args_tbl = emitter.temp('G');
                let slot_var = emitter.temp('N');
                let arg_var = emitter.temp('K');
                let mut stage_item = vec![
                    increase(ast.name(slot_var), ast.number(1)),
                    assign(ast.index(ast.name(fns), ast.name(slot_var)), ast.fixed("Handler")),
                    assign(ast.index(ast.name(arities), ast.name(slot_var)), ast.number(arguments.len() as f64)),
                ];
                if arguments.len() == 1 {
                    stage_item.push(increase(ast.name(arg_var), ast.number(1)));
                    stage_item.push(assign(ast.index(ast.name(args_tbl), ast.name(arg_var)), arguments[0]));
                } else {
                    for (offset, arg) in arguments.iter().enumerate() {
                        let at = ast.add(ast.name(arg_var), ast.number((offset + 1) as f64));
                        stage_item.push(assign(ast.index(ast.name(args_tbl), at), *arg));
                    }
                    stage_item.push(increase(ast.name(arg_var), ast.number(arguments.len() as f64)));
                }
                let mut loop_body = item_decode;
                if has_checks {
                    loop_body.push(when(ast.fixed("Handler"), stage_item));
                } else {
                    loop_body.extend(stage_item);
                }
                loop_body.push(increase(ast.name(byte), ast.number(stride)));
                let run_loop = vec![
                    local(byte, ast.name(start_byte)),
                    local(fns, emitter.piece(Piece::StagedFns)),
                    local(arities, emitter.piece(Piece::StagedArities)),
                    local(args_tbl, emitter.piece(Piece::StagedArgs)),
                    local(slot_var, emitter.piece(Piece::StagedCount)),
                    local(arg_var, emitter.piece(Piece::StagedArgCount)),
                    Stmt::For { variable: item_var, from: ast.number(1), to: ast.name(count), body: loop_body },
                    assign(emitter.piece(Piece::StagedCount), ast.name(slot_var)),
                    assign(emitter.piece(Piece::StagedArgCount), ast.name(arg_var)),
                    when(ast.not(ast.fixed("Valid")), vec![Stmt::Break]),
                ];
                if has_checks {
                    out.extend(run_loop);
                } else {
                    out.push(when(ast.fixed("Handler"), run_loop));
                }
            } else {
                let mut loop_body = item_decode;
                loop_body.push(ast.call_statement(ast.call(ast.fixed("Handler"), arguments), CallStyle::OneLine));
                loop_body.push(increase(ast.name(byte), ast.number(stride)));
                out.push(when(
                    ast.fixed("Handler"),
                    vec![
                        local(byte, ast.name(start_byte)),
                        Stmt::For { variable: item_var, from: ast.number(1), to: ast.name(count), body: loop_body },
                    ],
                ));
            }
        } else {
            let mut loop_body = item_decode;
            loop_body.extend(self.deliver(event, arguments, CallStyle::OneLine));
            loop_body.push(increase(ast.name(byte), ast.number(stride)));
            out.push(local(byte, ast.name(start_byte)));
            out.push(Stmt::For { variable: item_var, from: ast.number(1), to: ast.name(count), body: loop_body });
            if has_checks {
                out.push(when(ast.not(ast.fixed("Valid")), vec![Stmt::Break]));
            }
        }
        out.push(assign(self.cursor(), ast.mul(ast.name(end_byte), ast.number(8))));
        out
    }

    fn read_action(&self, action: TagAction<'_>) -> Block<'a> {
        match action {
            TagAction::Single(event) => self.read_event(event),
            TagAction::Batch(event, batch) => self.read_batch(event, batch),
        }
    }

    fn dispatch(&self, low: usize, high: usize, actions: &[TagAction<'_>]) -> Block<'a> {
        let ast = self.emitter.ast;
        if high - low < 4 {
            if low == high {
                return self.read_action(actions[low - 1]);
            }
            // The branches first, as they are printed: reading an event names its temporaries.
            let branches = self.action_branches(low..high, actions);
            let otherwise = self.read_action(actions[high - 1]);
            return vec![Stmt::If { branches, otherwise: Some(otherwise) }];
        }
        let middle = (low + high) / 2;
        let lower = ast.binary(BinOp::Le, ast.fixed("Tag"), ast.number(middle as f64));
        vec![when_else(lower, self.dispatch(low, middle, actions), self.dispatch(middle + 1, high, actions))]
    }

    fn dispatch_heavy(&self, actions: &[TagAction<'_>], channel: &Channel) -> Block<'a> {
        let count = actions.len();
        let schema = self.emitter.schema;
        let heavy =
            channel.events.iter().take_while(|event| schema.events[event.event].weight > DEFAULT_WEIGHT).count();
        if heavy == 0 || heavy >= count {
            return self.dispatch(1, count, actions);
        }
        let branches = self.action_branches(1..heavy + 1, actions);
        let otherwise = self.dispatch(heavy + 1, count, actions);
        vec![Stmt::If { branches, otherwise: Some(otherwise) }]
    }

    fn action_branches(&self, ids: Range<usize>, actions: &[TagAction<'_>]) -> Vec<Branch<'a>> {
        let ast = self.emitter.ast;
        ids.map(|id| Branch {
            condition: ast.eq(ast.fixed("Tag"), ast.number(id as f64)),
            body: self.read_action(actions[id - 1]),
        })
        .collect()
    }

    fn byte_aligned_window(&self, channel: &Channel) -> bool {
        let layout = self.emitter.layout;
        channel.is_byte_aligned(layout)
            && channel.events.iter().all(|event| event.batch.is_none() && layout.node(event.node).bits <= 24)
    }

    fn frame_loop(&self, channel: &Channel) -> Stmt<'a> {
        let count = channel.symbol_count();
        assert!(
            !channel.events.is_empty(),
            "a channel with no events is read by `empty_channel_reader`, which has no loop"
        );
        let ast = self.emitter.ast;
        let ids = &channel.ids;
        let window = if self.byte_aligned_window(channel) {
            vec![
                local(Name::Fixed("Byte"), self.cursor_byte()),
                local(WordLocal::Shifted.name(0), ast.invoke(READU32, [self.source(), ast.fixed("Byte")])),
            ]
        } else {
            let shifted = ast.invoke(RSHIFT, [ast.name(WordLocal::Raw.name(0)), ast.fixed("Shift")]);
            vec![
                local(Name::Fixed("Byte"), self.cursor_byte()),
                local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])),
                local(WordLocal::Raw.name(0), ast.invoke(READU32, [self.source(), ast.fixed("Byte")])),
                local(WordLocal::Shifted.name(0), shifted),
            ]
        };
        let mut body = Vec::new();
        let first = if ids.sends_ids() {
            body.extend(window);
            body.extend([self.tag(channel), when(ast.eq(ast.fixed("Tag"), ast.number(0)), vec![Stmt::Break])]);
            // Even fixed-width codes can have unused high tag values; reject them instead of
            // falling into the final `else` branch.
            if ids.is_even() && count < ((1usize << ids.first_bits()) - 1) {
                body.push(when(ast.gt(ast.fixed("Tag"), ast.number(count as f64)), self.refuse_in_loop()));
            }
            let mut actions: Vec<TagAction<'_>> = channel.events.iter().map(TagAction::Single).collect();
            for event in &channel.events {
                if let Some(batch) = &event.batch {
                    actions.push(TagAction::Batch(event, batch));
                }
            }
            body.extend(self.dispatch_heavy(&actions, channel));
            ids.first_bits()
        } else {
            let lone = &channel.events[0];
            if self.is_inline(lone) {
                body.extend(window);
                body.extend(self.read_inline(lone, true));
            } else {
                if self.takes_first_word(lone) {
                    body.extend(window);
                }
                body.extend(self.read_event(lone));
            }
            self.emitter.layout.node(lone.node).min_bits
        };
        let more = ast.binary(BinOp::Le, ast.add(self.cursor(), ast.number(first)), self.bit_limit());
        Stmt::While { condition: more, body }
    }

    fn tag(&self, channel: &Channel) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let ids = &channel.ids;
        let window = ast.name(WordLocal::Shifted.name(0));
        if ids.is_even() {
            return local(Name::Fixed("Tag"), ast.invoke(BAND, [window, ast.hex(mask(ids.first_bits()))]));
        }
        let at = ast.add(ast.invoke(BAND, [window, ast.hex(mask(ids.bits()))]), ast.number(1));
        local_number(Name::Fixed("Tag"), ast.index(ast.fixed("Ids"), at))
    }

    /// Copies `Length` (>= 1) bytes from `Frame[0..]` into `Source[0..]`: uses unrolled `Copy32`
    /// plus overlapping word stores up to `INLINE_COPY_MAX`, and `buffer.copy` past that.
    fn copy_frame_bytes(&self) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let len = ast.fixed("Length");
        let frame = ast.fixed("Frame");
        let src = self.source();
        let whole_frame = [src, ast.number(0), frame, ast.number(0), len];

        let offset = emitter.temp('C');
        let end32 = emitter.temp('C');
        let end8 = emitter.temp('C');
        let copy_word = |at: ExprId| ast.run(ast.invoke(WRITEF64, [src, at, ast.invoke(READF64, [frame, at])]));
        let tail_8 = ast.sub(len, ast.number(8));
        let ge8 = vec![
            local(offset, ast.number(0)),
            local(end32, ast.sub(len, ast.number(32))),
            Stmt::While {
                condition: ast.le(ast.name(offset), ast.name(end32)),
                body: vec![
                    ast.run(emitter.call(Piece::Copy32, [src, ast.name(offset), frame, ast.name(offset)])),
                    increase(ast.name(offset), ast.number(32)),
                ],
            },
            local(end8, tail_8),
            Stmt::While {
                condition: ast.le(ast.name(offset), ast.name(end8)),
                body: vec![copy_word(ast.name(offset)), increase(ast.name(offset), ast.number(8))],
            },
            when(ast.lt(ast.name(offset), len), vec![copy_word(tail_8)]),
        ];

        let tail_4 = ast.sub(len, ast.number(4));
        let ge4 = vec![
            ast.run(ast.invoke(WRITEU32, [src, ast.number(0), ast.invoke(READU32, [frame, ast.number(0)])])),
            ast.run(ast.invoke(WRITEU32, [src, tail_4, ast.invoke(READU32, [frame, tail_4])])),
        ];

        let tail_1 = ast.sub(len, ast.number(1));
        let ge2 = vec![
            ast.run(ast.invoke(WRITEU16, [src, ast.number(0), ast.invoke(READU16, [frame, ast.number(0)])])),
            ast.run(ast.invoke(WRITEU8, [src, tail_1, ast.invoke(READU8, [frame, tail_1])])),
        ];

        let eq1 = vec![ast.run(ast.invoke(WRITEU8, [src, ast.number(0), ast.invoke(READU8, [frame, ast.number(0)])]))];

        Stmt::If {
            branches: vec![
                Branch {
                    condition: ast.gt(len, emitter.piece(Piece::InlineCopyMax)),
                    body: vec![ast.run(ast.invoke(BUFFER_COPY, whole_frame))],
                },
                Branch { condition: ast.gt(len, ast.number(7)), body: ge8 },
                Branch { condition: ast.gt(len, ast.number(3)), body: ge4 },
                Branch { condition: ast.gt(len, ast.number(1)), body: ge2 },
            ],
            otherwise: Some(eq1),
        }
    }

    /// Copies the frame into the scratch buffer `Source`. The scratch buffer is padded past
    /// the frame so a read of a whole word at its end stays inside, and reads zeros.
    fn copy_frame(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        let pad = read_pad(self.emitter.layout);
        let padded = ast.add(ast.fixed("Length"), self.emitter.piece(Piece::ReadPad));
        let scratch_len = ast.fixed("ScratchLen");
        let grown_len = ast.invoke(MAX, [padded, ast.mul(scratch_len, ast.number(2))]);
        let mut out = vec![
            local(Name::Fixed("Source"), self.emitter.piece(Piece::ReadScratch)),
            local(Name::Fixed("ScratchLen"), self.emitter.piece(Piece::ReadScratchLen)),
            // Taken while in use, so a handler that reads another frame gets its own.
            assign(self.emitter.piece(Piece::ReadScratch), self.emitter.piece(Piece::Empty)),
            assign(self.emitter.piece(Piece::ReadScratchLen), ast.number(0)),
            when(
                ast.gt(padded, scratch_len),
                vec![assign(scratch_len, grown_len), assign(self.source(), ast.invoke(BUFFER_CREATE, [scratch_len]))],
            ),
            self.copy_frame_bytes(),
        ];
        if pad > MAX_STRAIGHT_PAD {
            let fill = [self.source(), ast.fixed("Length"), ast.number(0), self.emitter.piece(Piece::ReadPad)];
            out.push(ast.run(ast.invoke(BUFFER_FILL, fill)));
            return out;
        }
        let at = |offset: u32| ast.plus(ast.fixed("Length"), f64::from(offset));
        for offset in (0..pad / 8).map(|word| word * 8) {
            let start = at(offset);
            out.push(ast.run(ast.invoke(WRITEF64, [self.source(), start, ast.number(0)])));
        }
        if !pad.is_multiple_of(8) {
            out.push(ast.run(ast.invoke(WRITEU32, [self.source(), at(pad / 8 * 8), ast.number(0)])));
        }
        out
    }

    /// Ids are a prefix code: the frequent events have short ids. The table maps every
    /// window of `bits` bits to the event its low bits start with; 0 ends the frame. Even
    /// codes need none: the window's low bits are the id.
    fn id_table(&self, channel: &Channel) -> Option<Stmt<'a>> {
        let ids = &channel.ids;
        if ids.is_even() {
            return None;
        }
        let ast = self.emitter.ast;
        let mut symbols = vec![0u32; 1 << ids.bits()];
        for symbol in 0..=channel.symbol_count() as u32 {
            let IdCode { code, width } = ids.code(symbol);
            let mut window = code;
            while window < 1 << ids.bits() {
                symbols[window as usize] = symbol;
                window += 1 << width;
            }
        }
        let entries: Vec<Entry> =
            symbols.into_iter().map(|symbol| Entry { key: None, value: ast.number(symbol) }).collect();
        Some(typed_local(
            Name::Fixed(ChannelNames::of(channel).ids),
            "{ number }",
            ast.table(entries, TableStyle::OneLine),
        ))
    }

    /// The reader of a channel no event goes over. The only frame of no messages `Finish` makes
    /// is an empty one, which every reader accepts; any other frame there is refused.
    fn empty_channel_reader(&self, channel: &Channel) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let is_empty = ast.eq(ast.invoke(BUFFER_LEN, [ast.fixed("Frame")]), ast.number(0));
        // Only a hostile peer sends here, and the check is one call either way.
        let function = Function::new(
            Compile::Interpreted,
            vec![TypedName::new(Name::Fixed("Frame"), "buffer")],
            Some("boolean".into()),
            vec![Stmt::Return(vec![is_empty])],
        );
        Stmt::Function { name: Name::Fixed(ChannelNames::of(channel).reader), function }
    }

    /// Prepares the server staging buffers for a new frame. If an outer replay is active
    /// (re-entrant call) or threw an error, allocates fresh staging arrays so pending calls of an
    /// outer frame are never overwritten.
    fn reset_staged(&self) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        vec![
            when(
                emitter.piece(Piece::StagedBusy),
                vec![
                    assign(emitter.piece(Piece::StagedFns), ast.table(Vec::new(), TableStyle::OneLine)),
                    assign(emitter.piece(Piece::StagedArities), ast.table(Vec::new(), TableStyle::OneLine)),
                    assign(emitter.piece(Piece::StagedArgs), ast.table(Vec::new(), TableStyle::OneLine)),
                    assign(emitter.piece(Piece::StagedBusy), ast.boolean(false)),
                ],
            ),
            assign(emitter.piece(Piece::StagedCount), ast.number(0)),
            assign(emitter.piece(Piece::StagedArgCount), ast.number(0)),
        ]
    }

    /// Snapshots per-sender `@delta` state into `PrevDelta` so a frame that fails mid-way rolls
    /// back cleanly without leaving partial delta updates behind.
    fn snapshot_delta(&self) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let delta_key = emitter.temp('K');
        let delta_val = emitter.temp('V');
        let cloned = ast.table(Vec::new(), TableStyle::OneLine);
        let copy_entry = assign(
            ast.index(ast.cast(ast.fixed("PrevDelta"), "{ [string]: { [string]: any } }"), ast.name(delta_key)),
            ast.invoke(TABLE_CLONE, [ast.name(delta_val)]),
        );
        vec![
            typed_local(Name::Fixed("PrevDelta"), "{ [string]: { [string]: any } }?", ast.nil()),
            local(Name::Fixed("CurDelta"), ast.index(emitter.piece(Piece::DeltaKept), ast.fixed("Sender"))),
            when(
                ast.ne(ast.fixed("CurDelta"), ast.nil()),
                vec![
                    assign(ast.fixed("PrevDelta"), cloned),
                    Stmt::ForIn {
                        names: vec![delta_key, delta_val],
                        values: vec![ast.fixed("CurDelta")],
                        body: vec![copy_entry],
                    },
                ],
            ),
        ]
    }

    /// Rejects trailing garbage bytes or non-zero padding bits after the frame loop stops.
    /// When `E == ByteCursor` and `Cursor < ByteCursor * 8`, `E >= 1` and `Cursor & 7` is in
    /// `1..=7`, so reading byte `E - 1` and shifting right by `Cursor & 7` inspects only the
    /// unused high padding bits of the final bit byte.
    fn check_clean_eof(&self) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let end_byte = emitter.temp('E');
        let trailing_bits = ast.ne(
            ast.invoke(
                RSHIFT,
                [
                    ast.invoke(READU8, [self.source(), ast.sub(ast.name(end_byte), ast.number(1))]),
                    ast.invoke(BAND, [self.cursor(), ast.number(7)]),
                ],
            ),
            ast.number(0),
        );
        let bad_eof = ast.binary(
            BinOp::Or,
            ast.ne(ast.name(end_byte), ast.fixed("ByteCursor")),
            ast.binary(BinOp::And, ast.lt(self.cursor(), self.bit_limit()), trailing_bits),
        );
        when(
            ast.fixed("Valid"),
            vec![
                local(end_byte, ast.floor_div(ast.add(self.cursor(), ast.number(7)), ast.number(8))),
                when(bad_eof, vec![assign(ast.fixed("Valid"), ast.boolean(false))]),
            ],
        )
    }

    /// Commits a validated server frame by replaying staged calls, or rolls back `@delta` state
    /// and discards staged calls when the frame failed validation.
    fn finish_atomic(&self, rollback: DeltaRollback) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let replay = match self.mode {
            Mode::Serializer => ast.run(emitter.call(Piece::ReplayServer, [ast.fixed("Sender")])),
            Mode::Api => ast.run(emitter.call(Piece::ReplayApi, [])),
        };
        let on_valid = vec![
            when(ast.gt(emitter.piece(Piece::StagedCount), ast.number(0)), vec![replay]),
            Stmt::Return(vec![ast.boolean(true)]),
        ];
        let mut on_invalid = Vec::new();
        if matches!(rollback, DeltaRollback::RestorePrev) {
            on_invalid
                .push(assign(ast.index(emitter.piece(Piece::DeltaKept), ast.fixed("Sender")), ast.fixed("PrevDelta")));
        }
        on_invalid.push(when(
            ast.gt(emitter.piece(Piece::StagedCount), ast.number(0)),
            vec![ast.run(emitter.call(Piece::DropStaged, []))],
        ));
        on_invalid.push(Stmt::Return(vec![ast.boolean(false)]));
        when_else(ast.fixed("Valid"), on_valid, on_invalid)
    }

    fn read_frame(&self, channel: &Channel) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        emitter.begin_function();
        let atomic = self.is_atomic();
        let rollback = if atomic && channel.events.iter().any(|event| emitter.schema.events[event.event].is_delta()) {
            DeltaRollback::RestorePrev
        } else {
            DeltaRollback::None
        };
        let mut body = vec![
            local(Name::Fixed("Length"), ast.invoke(BUFFER_LEN, [ast.fixed("Frame")])),
            when(ast.eq(ast.fixed("Length"), ast.number(0)), vec![Stmt::Return(vec![ast.boolean(true)])]),
        ];
        body.extend(self.copy_frame());
        body.extend([
            local(Name::Fixed("Cursor"), ast.number(0)),
            local(Name::Fixed("ByteCursor"), ast.fixed("Length")),
        ]);
        if channel.events.iter().any(|event| self.has_instances(event.node)) {
            body.push(local(
                Name::Fixed("Instances"),
                ast.or(ast.fixed("Received"), self.emitter.piece(Piece::EmptyList)),
            ));
            body.push(local(Name::Fixed("InstanceCursor"), ast.number(0)));
        }
        if !channel.ids.is_even() {
            body.push(local(Name::Fixed("Ids"), ast.fixed(ChannelNames::of(channel).ids)));
        }
        if atomic {
            body.extend(self.reset_staged());
        }
        if matches!(rollback, DeltaRollback::RestorePrev) {
            body.extend(self.snapshot_delta());
        }
        body.push(local(Name::Fixed("Valid"), ast.boolean(true)));
        body.push(self.frame_loop(channel));
        if self.checks_values() {
            body.push(self.check_clean_eof());
        }
        body.push(when(
            ast.le(ast.fixed("Length"), self.emitter.piece(Piece::KeptScratchFrame)),
            vec![
                assign(self.emitter.piece(Piece::ReadScratch), self.source()),
                assign(self.emitter.piece(Piece::ReadScratchLen), ast.fixed("ScratchLen")),
            ],
        ));
        if atomic {
            body.push(self.finish_atomic(rollback));
        } else {
            body.push(Stmt::Return(vec![ast.fixed("Valid")]));
        }

        let mut parameters = vec![TypedName::new(Name::Fixed("Frame"), "buffer")];
        if channel.from == Side::Client {
            parameters.push(TypedName::new(Name::Fixed("Sender"), sender_type(self.mode)));
        }
        parameters.push(TypedName::new(Name::Fixed("Received"), "{ any }?"));
        let function = Function::new(Compile::Native, parameters, Some("boolean".into()), body);
        Stmt::Function { name: Name::Fixed(ChannelNames::of(channel).reader), function }
    }

    /// Every event reader of a channel, then the frame reader. `into_field` turns a reader
    /// into a store in the readers table, when the module keeps them in one.
    pub(crate) fn readers(&self, channel: &Channel, into_field: impl Fn(Stmt<'a>, ExprId) -> Stmt<'a>) -> Block<'a> {
        if channel.events.is_empty() {
            return vec![self.empty_channel_reader(channel), Stmt::Blank];
        }
        let mut out = Vec::new();
        for event in &channel.events {
            if !self.is_inline(event) {
                let reader = self.event_reader(event);
                out.push(match self.storage {
                    Storage::Tables => into_field(reader, self.reader_callee(event)),
                    Storage::Locals => reader,
                });
                out.push(Stmt::Blank);
            }
        }

        if let Some(table) = self.id_table(channel) {
            out.push(table);
            out.push(Stmt::Blank);
        }
        out.push(self.read_frame(channel));
        out.push(Stmt::Blank);
        out
    }
}
