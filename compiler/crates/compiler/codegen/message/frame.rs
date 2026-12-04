//! Reading a whole frame: a channel's frame reader (`ChannelNames::reader`) copies the frame into a
//! padded scratch buffer and loops over its messages, reading each event id and calling the
//! event's reader. A small event with no tails is read inline in the loop. A reader knows only
//! its own channel's ids, so a frame sent to the other remote cannot deliver its events.
//!
//! A refused message stops the loop: the function returns false and no later message of the
//! frame is read.

use std::ops::Range;

use super::groups::GroupReads;
use super::head::FirstWord;
use super::read::{ReadContext, Reader, reader_name};
use super::segments::is_wide;
use super::values::{Limit, LimitRun, any_non_finite};
use crate::codegen::declarations::handler_names;
use crate::codegen::luau_types::sender_type;
use crate::codegen::options::{Mode, Storage};
use crate::codegen::pieces::Piece;
use crate::layout::{Channel, Codec, EventLayout, IdCode, LeafKind, LeafSlot, Remote, mask};
use crate::luau::builtins::{BAND, BUFFER_COPY, BUFFER_CREATE, BUFFER_FILL, BUFFER_LEN, MAX, READU32, RSHIFT};
use crate::luau::{
    BinOp, Block, Branch, Compile, Entry, ExprId, Name, Stmt, TableStyle, TypedName, assign, increase, local, when,
    when_else,
};
use crate::schema::{DEFAULT_WEIGHT, Role, Side};

/// The largest frame whose scratch buffer a reader keeps for the next frame. A larger frame's
/// is dropped, and the next frame makes one of its own size: a single frame of 2 MB kept 2 MB
/// alive otherwise. The buffer doubles as it grows, so a kept one is at most twice this. The
/// frame's length is tested, not the buffer's: `buffer.len` added 12 ns to every frame.
const KEPT_SCRATCH_FRAME: u32 = 65536;

/// What a channel's generated function and table are called.
pub struct ChannelNames {
    /// The function that reads the frames sent over the channel's remote, which the runtime and
    /// a codec's user call by this name.
    pub reader: &'static str,
    /// The table from a long id to its event (see `Reader::id_table`).
    pub ids: &'static str,
}

impl ChannelNames {
    /// The names of `channel`'s reader and id table.
    pub fn of(channel: &Channel) -> ChannelNames {
        let (reader, ids) = match (channel.from, channel.remote) {
            (Side::Client, Remote::Reliable) => ("ReadReliableOnServer", "RELIABLE_ON_SERVER_IDS"),
            (Side::Client, Remote::Unreliable) => ("ReadUnreliableOnServer", "UNRELIABLE_ON_SERVER_IDS"),
            (Side::Server, Remote::Reliable) => ("ReadReliableOnClient", "RELIABLE_ON_CLIENT_IDS"),
            (Side::Server, Remote::Unreliable) => ("ReadUnreliableOnClient", "UNRELIABLE_ON_CLIENT_IDS"),
        };
        ChannelNames { reader, ids }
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
    /// `statement` makes that call a statement, `Stmt::Call` or `Stmt::CallLines`.
    pub(super) fn deliver(
        &self,
        event: &EventLayout,
        values: Vec<ExprId>,
        statement: fn(ExprId) -> Stmt<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let name: &'a str = &emitter.schema.events[event.event].name;
        let handler = || ast.field(ast.fixed(handler_names(self.from).table), name);
        let record = || ast.field(ast.fixed("EVENTS"), name);
        let peer = || if self.from == Side::Client { ast.fixed("Sender") } else { ast.nil() };
        let call_handler = |call: ExprId| {
            vec![local(Name::Fixed("Handler"), handler()), when(ast.fixed("Handler"), vec![statement(call)])]
        };
        match (self.mode, event.role) {
            (Mode::Codec, _) => {
                let mut arguments = values;
                if self.from == Side::Client {
                    arguments.insert(0, ast.fixed("Sender"));
                }
                call_handler(ast.call(ast.fixed("Handler"), arguments))
            }
            // The runtime's Deliver runs the handler, through the record if the message has
            // middleware: a record is made by the first middleware, so most messages have none.
            (Mode::Api, Role::Message) => {
                let mut arguments = vec![record(), ast.fixed("Handler"), peer()];
                arguments.extend(values);
                call_handler(ast.invoke("DELIVER", arguments))
            }
            (Mode::Api, Role::Request(_)) => {
                let mut arguments = vec![handler(), peer()];
                arguments.extend(values);
                vec![statement(ast.method(record(), "HandleInvoke", arguments))]
            }
            // A reply's values are its call id, whether the call succeeded, and the results or
            // the reason it failed, as the variant it holds was read.
            (Mode::Api, Role::Reply(_)) => {
                let mut arguments = vec![peer()];
                arguments.extend(values);
                vec![statement(ast.invoke("COMPLETE", arguments))]
            }
        }
    }

    /// Whether an event is read inline in the frame loop: it has no tails, and its head is not
    /// split into segments (`is_wide`). A head of many words short of that stays inline: reading
    /// Bench's 7-word Input with a reader of its own took 156 to 168 ns a message, and
    /// KitchenSink's 35-field WideEvent was no faster out of line.
    fn is_inline(&self, event: &EventLayout) -> bool {
        self.emitter.layout.tails(event.node).is_empty() && !is_wide(self.emitter.layout, event.node)
    }

    /// Reads a small event in the loop, its id and head in the words the loop already read.
    fn read_inline(&self, event: &EventLayout) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let context = ReadContext::default();
        let node = event.node;
        let bits = emitter.layout.node(node).bits;
        let mut out =
            vec![when(ast.gt(ast.add(self.cursor(), ast.number(bits)), self.bit_limit()), self.refuse_in_loop())];
        out.extend(self.load_head(context, node, FirstWord::Loaded));
        let leaves = emitter.layout.leaves(node);
        let extract = |slot: LeafSlot| self.extract(context, &leaves[slot.0 as usize]);
        let GroupReads { statements: reads, digits } = self.group_reads(node, extract, || self.refuse_in_loop(), None);
        let mut values = Vec::new();
        let mut checks = Vec::new();
        let mut floats = Vec::new();
        // Leaves in a row with the same largest value are checked at once.
        let mut run = LimitRun::default();
        let end_run = |checks: &mut Block<'a>, run: &mut LimitRun<'a>| {
            if let Some(test) = run.take(ast) {
                checks.push(when(test, self.refuse_in_loop()));
            }
        };
        let is_float = |slot: usize| matches!(leaves[slot].kind, LeafKind::Value(Codec::F32));
        let float_alone = |slot: usize| {
            is_float(slot) && !(slot > 0 && is_float(slot - 1)) && !(slot + 1 < leaves.len() && is_float(slot + 1))
        };
        for (slot, (leaf, digit)) in leaves.iter().zip(digits).enumerate() {
            // Floats in a row are checked at once.
            if !is_float(slot) && !floats.is_empty() {
                checks.push(when(any_non_finite(ast, &std::mem::take(&mut floats)), self.refuse_in_loop()));
            }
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
            if matches!(leaf.kind, LeafKind::Value(Codec::F64 { high: true })) {
                let low = *values.last().expect("a double's low word comes first");
                let high = emitter.temp('V');
                checks.push(local(high, self.extract(context, leaf)));
                let refused = self.non_finite_double(ast.name(high));
                checks.push(when(refused, self.refuse_in_loop()));
                values.push(self.emitter.call(Piece::BitsF64, [low, ast.name(high)]));
                continue;
            }
            let stored = emitter.temp('V');
            if float_alone(slot) {
                checks.push(local(stored, self.extract(context, leaf)));
                checks.push(when(self.lone_non_finite(context, leaf, ast.name(stored)), self.refuse_in_loop()));
                values.push(self.leaf_value(context, leaf, ast.name(stored)));
                continue;
            }
            if is_float(slot) {
                // Checked with the floats beside it, at once.
                checks.push(local(stored, self.leaf_value(context, leaf, self.extract(context, leaf))));
                floats.push(stored);
                values.push(ast.name(stored));
                continue;
            }
            match leaf.check_max {
                Some(max) => {
                    let limit = Limit { stored, max };
                    if !run.joins(limit) {
                        end_run(&mut checks, &mut run);
                    }
                    run.push(limit);
                    checks.push(local(stored, self.extract(context, leaf)));
                    values.push(self.leaf_value(context, leaf, ast.name(stored)));
                }
                None => values.push(self.leaf_value(context, leaf, self.extract(context, leaf))),
            }
        }
        end_run(&mut checks, &mut run);
        if !floats.is_empty() {
            checks.push(when(any_non_finite(ast, &floats), self.refuse_in_loop()));
        }
        out.extend(checks);
        out.extend(reads);
        let arguments = self.field_values(node, &values, &[], &[]);
        out.extend(self.deliver(event, arguments, Stmt::CallLines));
        out.push(increase(self.cursor(), ast.number(bits)));
        out
    }

    /// Reads one message of `event` in the frame loop: inline, or by calling its reader.
    fn read_event(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        if self.is_inline(event) {
            return self.read_inline(event);
        }
        let mut out = Vec::new();
        let mut arguments = vec![self.source(), self.cursor(), ast.fixed("ByteCursor")];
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

    /// The loop over a frame's messages: each reads the event id, stops at id 0 or when too few
    /// bits are left for an id, and reads the message.
    fn frame_loop(&self, channel: &Channel) -> Stmt<'a> {
        let count = channel.events.len();
        assert!(count > 0, "a channel with no events is read by `empty_channel_reader`, which has no loop");
        let ast = self.emitter.ast;
        let ids = &channel.ids;
        let first = ids.first_bits();
        let window = || ast.invoke(RSHIFT, [ast.name(Name::Temp('A', 0)), ast.fixed("Shift")]);
        let tag = if !ids.is_even() {
            let at = ast.add(ast.invoke(BAND, [window(), ast.hex(mask(ids.bits))]), ast.number(1));
            Stmt::Local {
                name: Name::Fixed("Tag"),
                ty: Some("number".into()),
                value: Some(ast.index(ast.fixed("Ids"), at)),
            }
        } else {
            local(Name::Fixed("Tag"), ast.invoke(BAND, [window(), ast.hex(mask(first))]))
        };
        // `A0`, `Byte` and `Shift` are left for an inline event's head to use.
        let mut body = vec![
            local(Name::Fixed("Byte"), self.cursor_byte()),
            local(Name::Fixed("Shift"), ast.invoke(BAND, [self.cursor(), ast.number(7)])),
            local(Name::Temp('A', 0), ast.invoke(READU32, [self.source(), ast.fixed("Byte")])),
            tag,
            when(ast.eq(ast.fixed("Tag"), ast.number(0)), vec![Stmt::Break]),
        ];
        body.extend(self.dispatch_heavy(count, channel));
        let more = ast.binary(BinOp::Le, ast.add(self.cursor(), ast.number(first)), self.bit_limit());
        Stmt::While { condition: more, body }
    }

    /// Copies the frame into the scratch buffer `Source`. The scratch buffer is padded past
    /// the frame so a read of a whole word at its end stays inside, and reads zeros.
    fn copy_frame(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        let padded = ast.add(ast.fixed("Length"), self.emitter.piece(Piece::ReadPad));
        let scratch_size = ast.invoke(BUFFER_LEN, [self.source()]);
        let grown = ast.invoke(BUFFER_CREATE, [ast.invoke(MAX, [padded, ast.mul(scratch_size, ast.number(2))])]);
        let whole_frame = [self.source(), ast.number(0), ast.fixed("Frame"), ast.number(0), ast.fixed("Length")];
        vec![
            local(Name::Fixed("Length"), ast.invoke(BUFFER_LEN, [ast.fixed("Frame")])),
            local(Name::Fixed("Source"), self.emitter.piece(Piece::ReadScratch)),
            // Taken while in use, so a handler that reads another frame gets its own.
            assign(self.emitter.piece(Piece::ReadScratch), self.emitter.piece(Piece::Empty)),
            when(ast.gt(padded, scratch_size), vec![assign(self.source(), grown)]),
            Stmt::Call(ast.invoke(BUFFER_COPY, whole_frame)),
            Stmt::Call(ast.invoke(
                BUFFER_FILL,
                [self.source(), ast.fixed("Length"), ast.number(0), self.emitter.piece(Piece::ReadPad)],
            )),
        ]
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
        let mut symbols = vec![0u32; 1 << ids.bits];
        for symbol in 0..=channel.events.len() as u32 {
            let IdCode { code, width } = ids.code(symbol);
            let mut window = code;
            while window < 1 << ids.bits {
                symbols[window as usize] = symbol;
                window += 1 << width;
            }
        }
        let entries: Vec<Entry> =
            symbols.into_iter().map(|symbol| Entry { key: None, value: ast.number(symbol) }).collect();
        Some(Stmt::Local {
            name: Name::Fixed(ChannelNames::of(channel).ids),
            ty: Some("{ number }".into()),
            value: Some(ast.table(entries, TableStyle::OneLine)),
        })
    }

    /// The reader of a channel no event goes over. The only frame of no messages `Finish` makes
    /// is an empty one, which every reader accepts; any other frame there is refused.
    fn empty_channel_reader(&self, channel: &Channel) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let is_empty = ast.eq(ast.invoke(BUFFER_LEN, [ast.fixed("Frame")]), ast.number(0));
        Stmt::Function {
            // Only a hostile peer sends here, and the check is one call either way.
            compile: Compile::Interpreted,
            name: Name::Fixed(ChannelNames::of(channel).reader),
            parameters: vec![TypedName::new(Name::Fixed("Frame"), "buffer")],
            returns: Some("boolean".into()),
            body: vec![Stmt::Return(vec![is_empty])],
        }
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
                ast.le(ast.fixed("Length"), ast.number(KEPT_SCRATCH_FRAME)),
                vec![assign(self.emitter.piece(Piece::ReadScratch), self.source())],
            ),
            Stmt::Return(vec![ast.fixed("Valid")]),
        ]);

        let mut parameters = vec![TypedName::new(Name::Fixed("Frame"), "buffer")];
        if channel.from == Side::Client {
            parameters.push(TypedName::new(Name::Fixed("Sender"), sender_type(self.mode)));
        }
        parameters.push(TypedName::new(Name::Fixed("Received"), "{ any }?"));
        Stmt::Function {
            compile: Compile::Native,
            name: Name::Fixed(ChannelNames::of(channel).reader),
            parameters,
            returns: Some("boolean".into()),
            body,
        }
    }

    /// Every event reader of a channel, then the frame reader. `into_field` turns a reader
    /// into a store in the readers table, when the module keeps them in one.
    pub fn readers(&self, channel: &Channel, into_field: impl Fn(Stmt<'a>, ExprId) -> Stmt<'a>) -> Block<'a> {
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
