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
use super::write::local_number;
use crate::codegen::declarations::handler_names;
use crate::codegen::emitter::WordLocal;
use crate::codegen::luau_types::sender_type;
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::{Piece, read_pad};
use crate::layout::{Channel, Encoding, EventLayout, IdCode, LeafKind, LeafSlot, Remote, mask};
use crate::luau::builtins::{
    BAND, BUFFER_COPY, BUFFER_CREATE, BUFFER_FILL, BUFFER_LEN, MAX, READU32, RSHIFT, WRITEF64, WRITEU32,
};
use crate::luau::{
    BinOp, Block, Branch, CallStyle, Compile, Entry, ExprId, Function, Name, Stmt, TableStyle, TypedName, assign,
    increase, local, typed_local, when, when_else,
};
use crate::schema::{DEFAULT_WEIGHT, Role, Side};

/// The largest `READ_PAD` written as zero words rather than with `buffer.fill`.
///
/// Measured in Studio native: 24B `writef64` stores ran in 3.8 ms vs 6.7 ms with `buffer.fill`
/// (42% faster on every frame for both server and client).
const MAX_STRAIGHT_PAD: u32 = 64;

/// What a channel's generated function and table are called.
pub(crate) struct ChannelNames {
    /// The function that reads the frames sent over the channel's remote, which the runtime and
    /// a serializer's user call by this name.
    pub reader: &'static str,
    /// The table from a long id to its event (see `Reader::id_table`).
    pub ids: &'static str,
}

impl ChannelNames {
    /// The names of `channel`'s reader and id table.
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
    /// The event's reader, as the frame loop calls it.
    fn reader_callee(&self, event: &EventLayout) -> ExprId {
        let ast = self.emitter.ast;
        let name: &'a str = &self.emitter.schema.events[event.event].name;
        match self.storage {
            Storage::Tables => ast.field(ast.fixed("READERS"), name),
            Storage::Locals => ast.name(reader_name(self.emitter, event)),
        }
    }

    /// Refuses the frame from inside the loop.
    fn refuse_in_loop(&self) -> Block<'a> {
        vec![assign(self.emitter.ast.fixed("Valid"), self.emitter.ast.boolean(false)), Stmt::Break]
    }

    /// Calls the event's handler, or the runtime function that runs it, with its values;
    /// `style` is how the call statement is printed.
    pub(super) fn deliver(&self, event: &EventLayout, values: Vec<ExprId>, style: CallStyle) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let name: &'a str = &emitter.schema.events[event.event].name;
        let handler = || ast.field(ast.fixed(handler_names(self.from).table), name);
        let record = || ast.field(ast.fixed("EVENTS"), name);
        let peer = || if self.from == Side::Client { ast.fixed("Sender") } else { ast.nil() };
        let call_handler = |call: ExprId| {
            vec![
                local(Name::Fixed("Handler"), handler()),
                when(ast.fixed("Handler"), vec![ast.call_statement(call, style)]),
            ]
        };
        match (self.mode, event.role) {
            (Mode::Serializer, _) => {
                let mut arguments = values;
                if self.from == Side::Client {
                    arguments.insert(0, ast.fixed("Sender"));
                }
                call_handler(ast.call(ast.fixed("Handler"), arguments))
            }
            // The runtime's Deliver runs the handler, through the record if the message has
            // middleware: a record is made by the first middleware, so most messages have none.
            // A `@sync` event calls the handler directly when no middleware is attached, skipping
            // coroutine dispatch. A message with no handler goes to the runtime's Unhandled.
            (Mode::Api, Role::Message) => {
                let declared = &emitter.schema.events[event.event];
                assert_eq!(
                    values.len(),
                    declared.fields.len(),
                    "a message delivers one value per field, as the API binds"
                );
                let unhandled = ast.call_statement(ast.invoke("UNHANDLED", [ast.string(name)]), CallStyle::OneLine);
                if declared.sync {
                    let mut direct_args = values.clone();
                    if self.from == Side::Client {
                        direct_args.insert(0, ast.fixed("Sender"));
                    }
                    let direct = ast.call_statement(ast.call(ast.fixed("Handler"), direct_args), style);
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
            // A reply's values are its call id, whether the call succeeded, and the results or
            // the reason it failed, as the variant it holds was read.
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

    /// Reads one message of `event` in the frame loop: inline, or by calling its reader.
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

    /// Picks the event `Tag` names among events `low..=high` by binary search.
    fn dispatch(&self, low: usize, high: usize, channel: &Channel) -> Block<'a> {
        let ast = self.emitter.ast;
        if high - low < 4 {
            if low == high {
                return self.read_event(&channel.events[low - 1]);
            }
            // The branches first, as they are printed: reading an event names its temporaries.
            let branches = self.event_branches(low..high, channel);
            let otherwise = self.read_event(&channel.events[high - 1]);
            return vec![Stmt::If { branches, otherwise: Some(otherwise) }];
        }
        let middle = (low + high) / 2;
        let lower = ast.binary(BinOp::Le, ast.fixed("Tag"), ast.number(middle as f64));
        vec![when_else(lower, self.dispatch(low, middle, channel), self.dispatch(middle + 1, high, channel))]
    }

    /// Picks the event `Tag` names: the events heavier than the default first, in turn, as the
    /// channel puts them first, then the rest by binary search.
    fn dispatch_heavy(&self, count: usize, channel: &Channel) -> Block<'a> {
        let schema = self.emitter.schema;
        let heavy =
            channel.events.iter().take_while(|event| schema.events[event.event].weight > DEFAULT_WEIGHT).count();
        if heavy == 0 || heavy >= count {
            return self.dispatch(1, count, channel);
        }
        let branches = self.event_branches(1..heavy + 1, channel);
        let otherwise = self.dispatch(heavy + 1, count, channel);
        vec![Stmt::If { branches, otherwise: Some(otherwise) }]
    }

    /// `Tag == id then <read event id>`, for each id in `ids`.
    fn event_branches(&self, ids: Range<usize>, channel: &Channel) -> Vec<Branch<'a>> {
        let ast = self.emitter.ast;
        ids.map(|id| Branch {
            condition: ast.eq(ast.fixed("Tag"), ast.number(id as f64)),
            body: self.read_event(&channel.events[id - 1]),
        })
        .collect()
    }

    /// The loop over a frame's messages. With ids, each turn reads the event id, stops at id 0 or
    /// when too few bits are left for an id, and reads the message. Without ids, each turn reads
    /// the channel's one event, and stops when too few bits are left for it.
    fn frame_loop(&self, channel: &Channel) -> Stmt<'a> {
        let count = channel.events.len();
        assert!(count > 0, "a channel with no events is read by `empty_channel_reader`, which has no loop");
        let ast = self.emitter.ast;
        let ids = &channel.ids;
        // The window `A0`, `W0`, `Byte`, `Shift` is the loop's first word: an inline event's head
        // reads from it, and a reader that takes its first word (`W0`) is handed it. A lone event
        // that needs neither skips the window.
        let shifted = ast.invoke(RSHIFT, [ast.name(WordLocal::Raw.name(0)), ast.fixed("Shift")]);
        let window = vec![
            local(Name::Fixed("Byte"), self.cursor_byte()),
            local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])),
            local(WordLocal::Raw.name(0), ast.invoke(READU32, [self.source(), ast.fixed("Byte")])),
            local(WordLocal::Shifted.name(0), shifted),
        ];
        let mut body = Vec::new();
        let first = if ids.sends_ids() {
            body.extend(window);
            body.extend([self.tag(channel), when(ast.eq(ast.fixed("Tag"), ast.number(0)), vec![Stmt::Break])]);
            body.extend(self.dispatch_heavy(count, channel));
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
            // The fewest bits one message takes.
            self.emitter.layout.node(lone.node).min_bits
        };
        let more = ast.binary(BinOp::Le, ast.add(self.cursor(), ast.number(first)), self.bit_limit());
        Stmt::While { condition: more, body }
    }

    /// `Tag`: the id the window `W0` starts with, from the channel's table unless its codes
    /// are even.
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

    /// Copies the frame into the scratch buffer `Source`. The scratch buffer is padded past
    /// the frame so a read of a whole word at its end stays inside, and reads zeros.
    fn copy_frame(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        let pad = read_pad(self.emitter.layout);
        let padded = ast.add(ast.fixed("Length"), self.emitter.piece(Piece::ReadPad));
        let scratch_len = ast.fixed("ScratchLen");
        let grown_len = ast.invoke(MAX, [padded, ast.mul(scratch_len, ast.number(2))]);
        let whole_frame = [self.source(), ast.number(0), ast.fixed("Frame"), ast.number(0), ast.fixed("Length")];
        let mut out = vec![
            local(Name::Fixed("Length"), ast.invoke(BUFFER_LEN, [ast.fixed("Frame")])),
            local(Name::Fixed("Source"), self.emitter.piece(Piece::ReadScratch)),
            local(Name::Fixed("ScratchLen"), self.emitter.piece(Piece::ReadScratchLen)),
            // Taken while in use, so a handler that reads another frame gets its own.
            assign(self.emitter.piece(Piece::ReadScratch), self.emitter.piece(Piece::Empty)),
            assign(self.emitter.piece(Piece::ReadScratchLen), ast.number(0)),
            when(
                ast.gt(padded, scratch_len),
                vec![assign(scratch_len, grown_len), assign(self.source(), ast.invoke(BUFFER_CREATE, [scratch_len]))],
            ),
            ast.run(ast.invoke(BUFFER_COPY, whole_frame)),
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
        for symbol in 0..=channel.events.len() as u32 {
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

    /// The reader of a channel with events.
    fn read_frame(&self, channel: &Channel) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        emitter.begin_function();
        let mut body = self.copy_frame();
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
        body.extend([
            local(Name::Fixed("Valid"), ast.boolean(true)),
            self.frame_loop(channel),
            when(
                ast.le(ast.fixed("Length"), self.emitter.piece(Piece::KeptScratchFrame)),
                vec![
                    assign(self.emitter.piece(Piece::ReadScratch), self.source()),
                    assign(self.emitter.piece(Piece::ReadScratchLen), ast.fixed("ScratchLen")),
                ],
            ),
            Stmt::Return(vec![ast.fixed("Valid")]),
        ]);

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
