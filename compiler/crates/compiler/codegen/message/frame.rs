//! Reading a whole frame: `ReadOnServer` or `ReadOnClient` copies the frame into a padded
//! scratch buffer and loops over its messages, reading each event id and calling the event's
//! reader. A small event with no tails is read inline in the loop.
//!
//! A refused message stops the loop: the function returns false and no later message of the
//! frame is read.

use super::head::FirstWord;
use super::pieces::is_wide;
use super::read::{ReadContext, Reader, reader_name};
use crate::codegen::luau_types::sender_type;
use crate::codegen::module::{Mode, Storage};
use crate::layout::{Codec, Direction, EventLayout, LeafKind, LeafSlot, mask};
use crate::luau::builtins::{BAND, COPY, CREATE, FILL, LEN, MAX, READU32, RSHIFT};
use crate::luau::{BinOp, Block, Entry, ExprId, Name, Parameter, Stmt, TableStyle, assign, increase, local, when};
use crate::schema::{ERROR_REASON, RESULT_OK, Role, Side, UNION_TAG};

/// The table of handlers for events from `from`.
pub fn handlers_table(from: Side) -> &'static str {
    match from {
        Side::Client => "SERVER_HANDLERS",
        Side::Server => "CLIENT_HANDLERS",
    }
}

impl<'a> Reader<'_, '_, 'a> {
    /// Every event reader of a direction, then the frame reader. `into_field` turns a reader
    /// into a store in the readers table, when the module keeps them in one.
    pub fn readers(&self, direction: &Direction, into_field: impl Fn(Stmt<'a>, ExprId) -> Stmt<'a>) -> Block<'a> {
        let mut out = Vec::new();
        for event in &direction.events {
            if !self.is_inline(event) {
                let reader = self.event_reader(event);
                out.push(match self.storage {
                    Storage::Tables => into_field(reader, self.reader_callee(event)),
                    Storage::Locals => reader,
                });
                out.push(Stmt::Blank);
            }
        }

        let table = self.id_table(direction);
        if let Some((_, statement)) = &table {
            out.push(statement.clone());
            out.push(Stmt::Blank);
        }
        out.push(self.read_frame(direction, table.map(|(name, _)| name)));
        out.push(Stmt::Blank);
        out
    }

    /// The function that reads a frame from one side: `ReadOnServer` or `ReadOnClient`.
    /// `ids` names the table from a long id to its event, if the direction has one.
    fn read_frame(&self, direction: &Direction, ids: Option<Name<'a>>) -> Stmt<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        emitter.begin_function();
        let mut body = self.copy_frame();
        body.extend([
            local(Name::Fixed("Cursor"), ast.number(0)),
            local(Name::Fixed("ByteCursor"), ast.fixed("Length")),
        ]);
        if direction.events.iter().any(|event| self.has_instances(event.node)) {
            body.push(local(Name::Fixed("Instances"), ast.or(ast.fixed("Received"), ast.fixed("EMPTY_LIST"))));
            body.push(local(Name::Fixed("InstanceCursor"), ast.number(0)));
        }
        if let Some(name) = ids {
            body.push(local(Name::Fixed("Ids"), ast.name(name)));
        }
        body.extend([
            local(Name::Fixed("Valid"), ast.boolean(true)),
            self.frame_loop(direction),
            assign(ast.fixed("READ_SCRATCH"), self.source()),
            Stmt::Return(vec![ast.fixed("Valid")]),
        ]);

        let mut parameters = vec![Parameter::new(Name::Fixed("Frame"), "buffer")];
        let function = match direction.from {
            Side::Client => {
                parameters.push(Parameter::new(Name::Fixed("Sender"), sender_type(self.mode)));
                "ReadOnServer"
            }
            Side::Server => "ReadOnClient",
        };
        parameters.push(Parameter::new(Name::Fixed("Received"), "{ any }?"));
        Stmt::Function { name: Name::Fixed(function), parameters, returns: "boolean".into(), body }
    }

    /// Copies the frame into the scratch buffer `Source`. The scratch buffer is padded past
    /// the frame so a read of a whole word at its end stays inside, and reads zeros.
    fn copy_frame(&self) -> Block<'a> {
        let ast = self.emitter.ast;
        let padded = ast.add(ast.fixed("Length"), ast.fixed("READ_PAD"));
        let scratch_size = ast.invoke(LEN, [self.source()]);
        let grown = ast.invoke(CREATE, [ast.invoke(MAX, [padded, ast.mul(scratch_size, ast.number(2))])]);
        let whole_frame = [self.source(), ast.number(0), ast.fixed("Frame"), ast.number(0), ast.fixed("Length")];
        vec![
            local(Name::Fixed("Length"), ast.invoke(LEN, [ast.fixed("Frame")])),
            local(Name::Fixed("Source"), ast.fixed("READ_SCRATCH")),
            // Taken while in use, so a handler that reads another frame gets its own.
            assign(ast.fixed("READ_SCRATCH"), ast.fixed("EMPTY")),
            when(ast.gt(padded, scratch_size), vec![assign(self.source(), grown)]),
            Stmt::Call(ast.invoke(COPY, whole_frame)),
            Stmt::Call(ast.invoke(FILL, [self.source(), ast.fixed("Length"), ast.number(0), ast.fixed("READ_PAD")])),
        ]
    }

    /// Whether an event is read inline in the frame loop: it has no tails and a narrow head.
    fn is_inline(&self, event: &EventLayout) -> bool {
        self.emitter.layout.tails(event.node).is_empty() && !is_wide(self.emitter.layout, event.node)
    }

    /// Ids are a prefix code: the frequent events have short ids. The table maps every
    /// window of `bits` bits to the event its low bits start with; 0 ends the frame.
    fn id_table(&self, direction: &Direction) -> Option<(Name<'a>, Stmt<'a>)> {
        let ids = direction.ids;
        if ids.short == 0 {
            return None;
        }
        let ast = self.emitter.ast;
        let mut symbols = vec![0u32; 1 << ids.bits];
        for symbol in 0..=direction.events.len() as u32 {
            let (code, bits) = ids.code(symbol);
            let mut window = code;
            while window < 1 << ids.bits {
                symbols[window as usize] = symbol;
                window += 1 << bits;
            }
        }
        let entries: Vec<Entry> =
            symbols.into_iter().map(|symbol| Entry { key: None, value: ast.number(symbol) }).collect();
        let name = match direction.from {
            Side::Client => "ON_SERVER_IDS",
            Side::Server => "ON_CLIENT_IDS",
        };
        let table =
            Stmt::Local(Name::Fixed(name), Some("{ number }".into()), Some(ast.table(entries, TableStyle::OneLine)));
        Some((Name::Fixed(name), table))
    }

    fn frame_loop(&self, direction: &Direction) -> Stmt<'a> {
        let ast = self.emitter.ast;
        let count = direction.events.len();
        let ids = direction.ids;
        let first = ids.first_bits();
        let window = || ast.invoke(RSHIFT, [ast.name(Name::Temp('A', 0)), ast.fixed("Shift")]);
        let tag = if ids.short > 0 {
            let at = ast.add(ast.invoke(BAND, [window(), ast.hex(mask(ids.bits))]), ast.number(1));
            Stmt::Local(Name::Fixed("Tag"), Some("number".into()), Some(ast.index(ast.fixed("Ids"), at)))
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
        if count > 0 {
            body.extend(self.dispatch(1, count, direction));
        }
        let more = ast.binary(BinOp::Le, ast.add(self.cursor(), ast.number(first)), self.bit_limit());
        Stmt::While(more, body)
    }

    /// Picks the event `Tag` names among events `low..=high` by binary search.
    fn dispatch(&self, low: usize, high: usize, direction: &Direction) -> Block<'a> {
        let ast = self.emitter.ast;
        if high - low < 4 {
            if low == high {
                return self.read_event(&direction.events[low - 1]);
            }
            let branches = (low..high)
                .map(|id| (ast.eq(ast.fixed("Tag"), ast.number(id as f64)), self.read_event(&direction.events[id - 1])))
                .collect();
            return vec![Stmt::If(branches, Some(self.read_event(&direction.events[high - 1])))];
        }
        let middle = (low + high) / 2;
        let lower = ast.binary(BinOp::Le, ast.fixed("Tag"), ast.number(middle as f64));
        vec![Stmt::If(
            vec![(lower, self.dispatch(low, middle, direction))],
            Some(self.dispatch(middle + 1, high, direction)),
        )]
    }

    /// Reads one message of `event` in the frame loop: inline, or by calling its reader.
    fn read_event(&self, event: &EventLayout) -> Block<'a> {
        let ast = self.emitter.ast;
        if self.is_inline(event) {
            assert!(!event.aligned, "an aligned event holds a list or map, so it has tails");
            return self.read_inline(event);
        }
        let mut out = Vec::new();
        if event.aligned {
            let past = ast.add(self.cursor(), ast.number(event.code_bits + 7));
            out.push(assign(self.cursor(), ast.invoke(BAND, [past, ast.hex(0xFFFF_FFF8)])));
            out.push(when(ast.gt(self.cursor(), self.bit_limit()), self.refuse_in_loop()));
        }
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
        let (reads, digits) = self.group_reads(node, extract, || self.refuse_in_loop(), None);
        let mut values = Vec::new();
        let mut checks = Vec::new();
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
            if matches!(leaf.kind, LeafKind::Value(Codec::F64 { high: true })) {
                let low = *values.last().expect("a double's low word comes first");
                let high = emitter.temp('V');
                checks.push(local(high, self.extract(context, leaf)));
                let refused = self.non_finite(context, leaf, ast.name(high)).expect("a double's high word");
                checks.push(when(refused, self.refuse_in_loop()));
                values.push(ast.invoke("BitsF64", [low, ast.name(high)]));
                continue;
            }
            let stored = emitter.temp('V');
            if let Some(refused) = self.non_finite(context, leaf, ast.name(stored)) {
                checks.push(local(stored, self.extract(context, leaf)));
                checks.push(when(refused, self.refuse_in_loop()));
                values.push(self.leaf_value(context, leaf, ast.name(stored)));
                continue;
            }
            match leaf.check_max {
                Some(max) => {
                    checks.push(local(stored, self.extract(context, leaf)));
                    checks.push(when(ast.gt(ast.name(stored), ast.number(max as f64)), self.refuse_in_loop()));
                    values.push(self.leaf_value(context, leaf, ast.name(stored)));
                }
                None => values.push(self.leaf_value(context, leaf, self.extract(context, leaf))),
            }
        }
        out.extend(checks);
        out.extend(reads);
        let arguments = self.field_values(node, &values, &[], &[]);
        out.extend(self.deliver(event, arguments, Stmt::CallLines));
        out.push(increase(self.cursor(), ast.number(bits)));
        out
    }

    /// Refuses the frame from inside the loop.
    fn refuse_in_loop(&self) -> Block<'a> {
        vec![assign(self.emitter.fixed("Valid"), self.emitter.ast.boolean(false)), Stmt::Break]
    }

    /// Calls the event's handler with its values; `statement` makes the handler's call a
    /// statement, `Stmt::Call` or `Stmt::CallLines`.
    pub(super) fn deliver(
        &self,
        event: &EventLayout,
        values: Vec<ExprId>,
        statement: fn(ExprId) -> Stmt<'a>,
    ) -> Block<'a> {
        let (emitter, ast) = (self.emitter, self.emitter.ast);
        let name: &'a str = &emitter.schema.events[event.event].name;
        let handler = || ast.field(ast.fixed(handlers_table(self.from)), name);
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
            (Mode::Api, Role::Message) => {
                let mut arguments = vec![ast.fixed("Handler"), peer()];
                arguments.extend(values);
                call_handler(ast.method(record(), "Handle", arguments))
            }
            (Mode::Api, Role::Request(_)) => {
                let mut arguments = vec![handler(), peer()];
                arguments.extend(values);
                vec![Stmt::Call(ast.method(record(), "HandleInvoke", arguments))]
            }
            (Mode::Api, Role::Reply(function)) => {
                let [call_id, result] = values[..] else { panic!("a reply is a call id and a union") };
                let mut succeeded = vec![peer(), call_id, ast.boolean(true)];
                let results = &emitter.schema.function(function).results;
                succeeded.extend(results.iter().map(|field| ast.field(result, &field.name)));
                let failed = vec![peer(), call_id, ast.boolean(false), ast.field(result, ERROR_REASON)];
                let ok = ast.eq(ast.field(result, UNION_TAG), ast.string(RESULT_OK));
                vec![Stmt::If(
                    vec![(ok, vec![Stmt::Call(ast.invoke("COMPLETE", succeeded))])],
                    Some(vec![Stmt::Call(ast.invoke("COMPLETE", failed))]),
                )]
            }
        }
    }

    fn reader_callee(&self, event: &EventLayout) -> ExprId {
        let ast = self.emitter.ast;
        let name: &'a str = &self.emitter.schema.events[event.event].name;
        match self.storage {
            Storage::Tables => ast.field(ast.fixed("READERS"), name),
            Storage::Locals => ast.name(reader_name(self.emitter, event)),
        }
    }
}
