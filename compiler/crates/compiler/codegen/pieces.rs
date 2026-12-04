//! The runtime a module carries in its own text. Each piece declares one name the generated
//! code reads or calls, and a module declares exactly the pieces its code used, with the
//! pieces those use in turn, so it never holds a function nothing calls.
//!
//! Generated code names a piece only through `Emitter::piece` and `Emitter::call`, which
//! record it. A piece's Luau is a line here or a function in `templates/`. A number that
//! depends on the schema or mode, such as `GAP`, is a constant `local` the compiler folds into
//! its uses, and a schema with delta events gets an `AppendTo` with a few more lines (see
//! `append_to_resetting_delta`); `PieceSettings` holds what both depend on.

use std::borrow::Cow;

use crate::layout::Layout;
use crate::luau::{Ast, Compile, Name, Stmt, local};

/// One name of the runtime. Declared in this order, so each piece comes after the pieces it
/// needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece {
    Header,
    HeaderBits,
    Gap,
    ReadPad,
    Sender,
    Empty,
    ReadScratch,
    StreamInstanceLists,
    DeltaSent,
    DeltaKept,
    DeltaWords,
    Forget,
    OnFull,
    NewStream,
    SetOnFull,
    IsEmpty,
    Finish,
    Fits,
    Full,
    BroadcastScratch,
    /// An empty stream as long as `Like`, made from a scratch stream that is reused. It measures
    /// with `buffer.len`, not the header's end, which keeps its cost (44) past what Luau inlines
    /// (about 26).
    ///
    /// Measured: inlined into every broadcast method, it took a twentieth off `FireAll` to 16
    /// players and added more than half to a large module's bytecode.
    Broadcast,
    Overflow,
    /// Appends one stream to another. It copies a tail of up to 48 bytes in `f64` words, which
    /// keep every bit pattern, NaNs included; past that it uses `buffer.copy`.
    ///
    /// Measured: `buffer.copy` took 30 ns at any size. Copied in `u32` words, 64 bytes took
    /// 60 ns, and 24 bytes 27 against 17.
    AppendTo,
    EmptyList,
    EmptyHandle,
    Handles,
    NewHandle,
    StreamInstances,
    AppendBits,
    WriteCoded,
    Peek,
    ReadCoded,
    HalfSqrt2,
    Sqrt2,
    /// A CFrame's position and its rotation's three smallest quaternion parts. Its locals are
    /// untyped, because Roblox's native code already knows they are numbers.
    ///
    /// Measured: typed locals ran no faster (77 ns a call either way), and typed parameters of
    /// a helper took longer.
    PackCFrame,
    UnpackRotation,
    /// A direction's point on the octahedron `|x| + |y| + |z| = 1`, its lower half folded out
    /// over the upper half's corners so that two coordinates from -1 to 1 name it. With no
    /// direction (zero, NaN or infinite) the first part is NaN, for the caller to refuse.
    PackUnit,
    /// The direction from `PackUnit`'s two parts, divided rather than scaled so that the middle
    /// step is 0 and the last 1 exactly.
    UnpackUnit,
    /// Each eight characters' seven bits, the first lowest, in seven bytes; the last
    /// characters, fewer than eight, in only the bytes their bits reach. `bit32.lshift` drops
    /// the fifth character's top three bits and `writeu16` keeps the sixth to eighth's low
    /// sixteen, so neither is masked. False if a byte is not ASCII, for the caller to refuse;
    /// what was written then goes unused.
    PackAscii,
    AsciiScratch,
    /// Every seven bits back as a character below 128, so any bytes make ASCII. The last group
    /// is read whole too: its bytes past the text are the frame's or the `READ_PAD` zeros
    /// after it, and the characters they make are past the length. Its second word is read
    /// from the group's fourth byte, so its bit 0 is the group's bit 24.
    UnpackAscii,
    FloatBits,
    F32Bits,
    BitsF32,
    F64Bits,
    BitsF64,
    MapTemplates,
    /// The bools of each byte, in a frozen list of eight, if copying a byte's list with
    /// `table.move` unpacks bools faster than testing each bit; nil if the bits win. The module
    /// times both when it loads, in functions marked native as the readers are.
    ///
    /// Measured: about 20% faster interpreted, as a Windows client runs, and 60% slower
    /// natively, as a server runs.
    BoolRows,
}

/// How a piece is declared.
enum Text {
    /// The piece's declaration, as Luau text.
    Luau(Cow<'static, str>),
    /// A constant `local` of this number.
    Number(u32),
}

impl Text {
    fn luau(text: &'static str) -> Text {
        Text::Luau(Cow::Borrowed(text))
    }
}

/// `READ_PAD`: the bytes past a frame that a reader of its widest head may read, two words more
/// than that head, and at least four words.
pub fn read_pad(layout: &Layout) -> u32 {
    let max_words = layout.events().map(|(_, event)| layout.node(event.node).words()).max().unwrap_or(0);
    max_words.max(2) * 4 + 8
}

/// What a module's pieces depend on, from its schema and mode: the numbers of the pieces that
/// are constants, and which text of `AppendTo` it gets.
pub struct PieceSettings {
    /// `GAP`: the bits a writer may reach past its cursor, kept clear of a stream's strings.
    pub gap: u32,
    /// `READ_PAD`: the zero bytes after a frame being read, so a reader's last word stays in it.
    pub read_pad: u32,
    /// `SENDER`: how many levels up from a runtime function's `error` the sender is.
    pub sender: u32,
    /// Whether the schema has delta events, whose writers keep what each stream last sent, so
    /// `AppendTo` must reset it.
    pub delta: bool,
}

/// `AppendTo` for a schema with delta events. When `From` holds delta messages, written
/// against what `From` last sent, `Stream`'s receiver ends up holding their values, so what
/// `Stream` last sent is forgotten and its next messages are sent whole.
///
/// `From`'s own record is emptied too, since the next stream it is appended to may have got
/// nothing from it, as when a scratch stream is reused after `Finish`. Emptied rather than
/// dropped: appending the same messages to a second stream must still find that `From` holds
/// delta messages, and forget what that stream last sent.
fn append_to_resetting_delta() -> String {
    let append_to = include_str!("templates/append_to.luau");
    let (first, rest) = append_to.split_once('\n').expect("AppendTo is a function");
    let reset = concat!(
        "\tlocal Sent = DELTA_SENT[From]\n",
        "\tif Sent then\n",
        "\t\tDELTA_SENT[Stream] = nil\n",
        "\t\ttable.clear(Sent)\n",
        "\tend\n",
    );
    format!("{first}\n{reset}{rest}")
}

impl Piece {
    /// Every piece, in the order they are declared.
    pub const ALL: [Piece; 48] = [
        Piece::Header,
        Piece::HeaderBits,
        Piece::Gap,
        Piece::ReadPad,
        Piece::Sender,
        Piece::Empty,
        Piece::ReadScratch,
        Piece::StreamInstanceLists,
        Piece::DeltaSent,
        Piece::DeltaKept,
        Piece::DeltaWords,
        Piece::Forget,
        Piece::OnFull,
        Piece::NewStream,
        Piece::SetOnFull,
        Piece::IsEmpty,
        Piece::Finish,
        Piece::Fits,
        Piece::Full,
        Piece::BroadcastScratch,
        Piece::Broadcast,
        Piece::Overflow,
        Piece::AppendTo,
        Piece::EmptyList,
        Piece::EmptyHandle,
        Piece::Handles,
        Piece::NewHandle,
        Piece::StreamInstances,
        Piece::AppendBits,
        Piece::WriteCoded,
        Piece::Peek,
        Piece::ReadCoded,
        Piece::HalfSqrt2,
        Piece::Sqrt2,
        Piece::PackCFrame,
        Piece::UnpackRotation,
        Piece::PackUnit,
        Piece::UnpackUnit,
        Piece::PackAscii,
        Piece::AsciiScratch,
        Piece::UnpackAscii,
        Piece::FloatBits,
        Piece::F32Bits,
        Piece::BitsF32,
        Piece::F64Bits,
        Piece::BitsF64,
        Piece::MapTemplates,
        Piece::BoolRows,
    ];

    /// The Luau name the piece declares.
    pub fn name(self) -> &'static str {
        match self {
            Piece::Header => "HEADER",
            Piece::HeaderBits => "HEADER_BITS",
            Piece::Gap => "GAP",
            Piece::ReadPad => "READ_PAD",
            Piece::Sender => "SENDER",
            Piece::Empty => "EMPTY",
            Piece::ReadScratch => "READ_SCRATCH",
            Piece::StreamInstanceLists => "STREAM_INSTANCES",
            Piece::DeltaSent => "DELTA_SENT",
            Piece::DeltaKept => "DELTA_KEPT",
            Piece::DeltaWords => "DELTA_WORDS",
            Piece::Forget => "Forget",
            Piece::OnFull => "OnFull",
            Piece::NewStream => "NewStream",
            Piece::SetOnFull => "SetOnFull",
            Piece::IsEmpty => "IsEmpty",
            Piece::Finish => "Finish",
            Piece::Fits => "Fits",
            Piece::Full => "Full",
            Piece::BroadcastScratch => "BROADCAST",
            Piece::Broadcast => "Broadcast",
            Piece::Overflow => "Overflow",
            Piece::AppendTo => "AppendTo",
            Piece::EmptyList => "EMPTY_LIST",
            Piece::EmptyHandle => "EMPTY_HANDLE",
            Piece::Handles => "HANDLES",
            Piece::NewHandle => "NewHandle",
            Piece::StreamInstances => "StreamInstances",
            Piece::AppendBits => "AppendBits",
            Piece::WriteCoded => "WriteCoded",
            Piece::Peek => "Peek",
            Piece::ReadCoded => "ReadCoded",
            Piece::HalfSqrt2 => "HALF_SQRT2",
            Piece::Sqrt2 => "SQRT2",
            Piece::PackCFrame => "PackCFrame",
            Piece::UnpackRotation => "UnpackRotation",
            Piece::PackUnit => "PackUnit",
            Piece::UnpackUnit => "UnpackUnit",
            Piece::PackAscii => "PackAscii",
            Piece::AsciiScratch => "ASCII_SCRATCH",
            Piece::UnpackAscii => "UnpackAscii",
            Piece::FloatBits => "FLOAT_BITS",
            Piece::F32Bits => "F32Bits",
            Piece::BitsF32 => "BitsF32",
            Piece::F64Bits => "F64Bits",
            Piece::BitsF64 => "BitsF64",
            Piece::MapTemplates => "MAP_TEMPLATES",
            Piece::BoolRows => "BOOL_ROWS",
        }
    }

    /// The pieces this one's Luau uses, each declared before it.
    fn needs(self, settings: &PieceSettings) -> &'static [Piece] {
        match self {
            Piece::NewStream => &[Piece::Header, Piece::HeaderBits],
            Piece::SetOnFull => &[Piece::OnFull],
            Piece::IsEmpty => &[Piece::HeaderBits],
            Piece::Finish => &[Piece::Header, Piece::HeaderBits, Piece::StreamInstanceLists],
            Piece::Fits => &[Piece::Gap],
            Piece::Full => &[Piece::Header, Piece::Sender, Piece::OnFull, Piece::IsEmpty, Piece::Fits],
            Piece::Broadcast => &[Piece::Header, Piece::HeaderBits, Piece::NewStream, Piece::BroadcastScratch],
            Piece::Overflow => &[Piece::Header, Piece::Sender, Piece::OnFull, Piece::IsEmpty],
            Piece::AppendTo if settings.delta => &[
                Piece::Header,
                Piece::HeaderBits,
                Piece::Gap,
                Piece::StreamInstanceLists,
                Piece::DeltaSent,
                Piece::Full,
            ],
            Piece::AppendTo => &[Piece::Header, Piece::HeaderBits, Piece::Gap, Piece::StreamInstanceLists, Piece::Full],
            Piece::NewHandle => &[Piece::EmptyHandle, Piece::Handles],
            Piece::StreamInstances => &[Piece::StreamInstanceLists],
            Piece::Forget => &[Piece::DeltaKept],
            Piece::WriteCoded => &[Piece::AppendBits],
            Piece::ReadCoded => &[Piece::Peek],
            Piece::PackCFrame => &[Piece::Sqrt2],
            Piece::UnpackRotation => &[Piece::HalfSqrt2, Piece::Sqrt2],
            Piece::UnpackAscii => &[Piece::AsciiScratch],
            Piece::F32Bits | Piece::BitsF32 | Piece::F64Bits | Piece::BitsF64 => &[Piece::FloatBits],
            Piece::Header
            | Piece::HeaderBits
            | Piece::Gap
            | Piece::ReadPad
            | Piece::Sender
            | Piece::Empty
            | Piece::ReadScratch
            | Piece::StreamInstanceLists
            | Piece::DeltaSent
            | Piece::DeltaKept
            | Piece::DeltaWords
            | Piece::OnFull
            | Piece::BroadcastScratch
            | Piece::EmptyList
            | Piece::EmptyHandle
            | Piece::Handles
            | Piece::AppendBits
            | Piece::Peek
            | Piece::HalfSqrt2
            | Piece::Sqrt2
            | Piece::PackUnit
            | Piece::UnpackUnit
            | Piece::PackAscii
            | Piece::AsciiScratch
            | Piece::FloatBits
            | Piece::MapTemplates
            | Piece::BoolRows => &[],
        }
    }

    /// How Luau runs the piece, if it is a function: natively when a message's writing or
    /// reading passes through it, interpreted when it only sets up a stream or reports an error.
    /// The coded count functions run only for a count past a few thousand, but are native.
    ///
    /// Measured: interpreted, a long count took five times as long to read or write (180
    /// against 37 ns).
    fn compile(self) -> Compile {
        match self {
            Piece::IsEmpty
            | Piece::Finish
            | Piece::Broadcast
            | Piece::AppendTo
            | Piece::AppendBits
            | Piece::WriteCoded
            | Piece::Peek
            | Piece::ReadCoded
            | Piece::PackCFrame
            | Piece::UnpackRotation
            | Piece::PackUnit
            | Piece::UnpackUnit
            | Piece::PackAscii
            | Piece::UnpackAscii
            | Piece::F32Bits
            | Piece::BitsF32
            | Piece::F64Bits
            | Piece::BitsF64 => Compile::Native,
            Piece::Header
            | Piece::HeaderBits
            | Piece::Gap
            | Piece::ReadPad
            | Piece::Sender
            | Piece::Empty
            | Piece::ReadScratch
            | Piece::StreamInstanceLists
            | Piece::DeltaSent
            | Piece::DeltaKept
            | Piece::DeltaWords
            | Piece::Forget
            | Piece::OnFull
            | Piece::NewStream
            | Piece::SetOnFull
            | Piece::Fits
            | Piece::Full
            | Piece::BroadcastScratch
            | Piece::Overflow
            | Piece::EmptyList
            | Piece::EmptyHandle
            | Piece::Handles
            | Piece::NewHandle
            | Piece::StreamInstances
            | Piece::HalfSqrt2
            | Piece::Sqrt2
            | Piece::AsciiScratch
            | Piece::FloatBits
            | Piece::MapTemplates
            | Piece::BoolRows => Compile::Interpreted,
        }
    }

    fn text(self, settings: &PieceSettings) -> Text {
        match self {
            Piece::Gap => Text::Number(settings.gap),
            Piece::ReadPad => Text::Number(settings.read_pad),
            Piece::Sender => Text::Number(settings.sender),
            Piece::Header => Text::luau("local HEADER = 24\n"),
            Piece::HeaderBits => Text::luau("local HEADER_BITS = 192\n"),
            Piece::Empty => Text::luau("local EMPTY = buffer.create(0)\n"),
            Piece::ReadScratch => Text::luau("local READ_SCRATCH = buffer.create(1024)\n"),
            Piece::StreamInstanceLists => Text::luau(
                "local STREAM_INSTANCES: { [Stream]: { any } } = setmetatable({}, { __mode = \"k\" }) :: any\n",
            ),
            // What each stream last sent of each delta event, by event name then field name.
            Piece::DeltaSent => Text::luau(
                "local DELTA_SENT: { [Stream]: { [string]: { [string]: any } } } = setmetatable({}, { __mode = \"k\" }) :: any\n",
            ),
            // What each sender's last message of each delta event held: by player on the
            // server, under `true` on a client.
            Piece::DeltaKept => Text::luau("local DELTA_KEPT: { [any]: { [string]: { [string]: any } } } = {}\n"),
            // The words of flags a delta event's writer made for its lists that may go by item.
            Piece::DeltaWords => Text::luau("local DELTA_WORDS: { number } = {}\n"),
            // Drops what a player that left last sent of the delta events.
            Piece::Forget => Text::luau("local function Forget(Player: any)\n\tDELTA_KEPT[Player] = nil\nend\n"),
            Piece::OnFull => Text::luau("local OnFull: ((Stream: Stream) -> ())? = nil\n"),
            Piece::NewStream => Text::luau(include_str!("templates/new_stream.luau")),
            Piece::SetOnFull => Text::luau(include_str!("templates/set_on_full.luau")),
            Piece::IsEmpty => Text::luau(include_str!("templates/is_empty.luau")),
            Piece::Finish => Text::luau(include_str!("templates/finish.luau")),
            Piece::Fits => Text::luau(include_str!("templates/fits.luau")),
            Piece::Full => Text::luau(include_str!("templates/full.luau")),
            Piece::BroadcastScratch => Text::luau("local BROADCAST = buffer.create(0)\n"),
            Piece::Broadcast => Text::luau(include_str!("templates/broadcast.luau")),
            Piece::Overflow => Text::luau(include_str!("templates/overflow.luau")),
            Piece::AppendTo if settings.delta => Text::Luau(Cow::Owned(append_to_resetting_delta())),
            Piece::AppendTo => Text::luau(include_str!("templates/append_to.luau")),
            Piece::EmptyList => Text::luau("local EMPTY_LIST: { any } = table.freeze({} :: { any })\n"),
            Piece::EmptyHandle => Text::luau("local EMPTY_HANDLE = InstanceHandle.new(nil)\n"),
            Piece::Handles => {
                Text::luau("local HANDLES: { [any]: InstanceHandle } = setmetatable({}, { __mode = \"k\" }) :: any\n")
            }
            Piece::NewHandle => Text::luau(include_str!("templates/new_handle.luau")),
            Piece::StreamInstances => Text::luau(include_str!("templates/stream_instances.luau")),
            Piece::AppendBits => Text::luau(include_str!("templates/append_bits.luau")),
            Piece::WriteCoded => Text::luau(include_str!("templates/write_coded.luau")),
            Piece::Peek => Text::luau(include_str!("templates/peek.luau")),
            Piece::ReadCoded => Text::luau(include_str!("templates/read_coded.luau")),
            Piece::HalfSqrt2 => Text::luau("local HALF_SQRT2 = 0.7071067811865476\n"),
            Piece::Sqrt2 => Text::luau("local SQRT2 = 1.4142135623730951\n"),
            Piece::PackCFrame => Text::luau(include_str!("templates/pack_cframe.luau")),
            Piece::UnpackRotation => Text::luau(include_str!("templates/unpack_rotation.luau")),
            Piece::PackUnit => Text::luau(include_str!("templates/pack_unit.luau")),
            Piece::UnpackUnit => Text::luau(include_str!("templates/unpack_unit.luau")),
            Piece::PackAscii => Text::luau(include_str!("templates/pack_ascii.luau")),
            Piece::AsciiScratch => Text::luau("local ASCII_SCRATCH = buffer.create(64)\n"),
            Piece::UnpackAscii => Text::luau(include_str!("templates/unpack_ascii.luau")),
            Piece::FloatBits => Text::luau("local FLOAT_BITS = buffer.create(8)\n"),
            Piece::F32Bits => Text::luau(include_str!("templates/f32_bits.luau")),
            Piece::BitsF32 => Text::luau(include_str!("templates/bits_f32.luau")),
            Piece::F64Bits => Text::luau(include_str!("templates/f64_bits.luau")),
            Piece::BitsF64 => Text::luau(include_str!("templates/bits_f64.luau")),
            Piece::MapTemplates => Text::luau(include_str!("templates/map_templates.luau")),
            Piece::BoolRows => Text::luau(include_str!("templates/bool_rows.luau")),
        }
    }
}

/// A set of pieces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pieces(u64);

impl Pieces {
    pub fn with(self, piece: Piece) -> Pieces {
        Pieces(self.0 | (1 << piece as u32))
    }

    pub fn contains(self, piece: Piece) -> bool {
        self.0 & (1 << piece as u32) != 0
    }

    /// Whether code that used these pieces writes into a stream, and calls `OnFull` when it
    /// fills: what `SetOnFull` sets is used only then.
    pub fn fills_streams(self) -> bool {
        self.contains(Piece::Full) || self.contains(Piece::Overflow)
    }

    /// These pieces and every piece they need.
    fn with_needs(self, settings: &PieceSettings) -> Pieces {
        // A piece's needs come before it, so going backwards meets a needed piece only after
        // everything that needs it.
        let mut pieces = self;
        for piece in Piece::ALL.into_iter().rev() {
            if pieces.contains(piece) {
                for needed in piece.needs(settings) {
                    pieces = pieces.with(*needed);
                }
            }
        }
        pieces
    }
}

/// The statements that declare `used` and the pieces it needs, in order: a blank line around
/// each piece longer than a line.
pub fn declare<'a>(ast: &Ast<'a>, used: Pieces, settings: &PieceSettings) -> Vec<Stmt<'a>> {
    let used = used.with_needs(settings);
    let mut out = Vec::new();
    let mut was_long = false;
    for piece in Piece::ALL.into_iter().filter(|piece| used.contains(*piece)) {
        let (statement, long) = match piece.text(settings) {
            Text::Luau(text) if piece.compile() == Compile::Native => {
                (Stmt::Verbatim(format!("@native\n{text}").into()), true)
            }
            Text::Luau(text) => {
                let long = text.lines().nth(1).is_some();
                (Stmt::Verbatim(text), long)
            }
            Text::Number(number) => (local(Name::Fixed(piece.name()), ast.number(number)), false),
        };
        if !out.is_empty() && (long || was_long) {
            out.push(Stmt::Blank);
        }
        out.push(statement);
        was_long = long;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: PieceSettings = PieceSettings { gap: 0, read_pad: 0, sender: 0, delta: false };
    const DELTA: PieceSettings = PieceSettings { delta: true, ..PLAIN };

    fn identifiers(text: &str) -> impl Iterator<Item = &str> {
        text.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
    }

    /// `text` with the words of its strings blanked, keeping what a backtick string
    /// interpolates, so a message's "call SetOnFull" is not a use.
    fn code(text: &str) -> String {
        let (mut quote, mut braces) = (None, 0);
        let mut out = String::new();
        for character in text.chars() {
            let in_text = match (quote, character) {
                (None, '"' | '`') => {
                    quote = Some(character);
                    true
                }
                (Some('`'), '{') => {
                    braces += 1;
                    false
                }
                (Some('`'), '}') if braces > 0 => {
                    braces -= 1;
                    false
                }
                (Some(open), _) if character == open && braces == 0 => {
                    quote = None;
                    true
                }
                (Some(_), _) => braces == 0,
                (None, _) => false,
            };
            out.push(if in_text { ' ' } else { character });
        }
        out
    }

    #[test]
    fn every_piece_is_listed_once_in_order() {
        for (index, piece) in Piece::ALL.into_iter().enumerate() {
            assert_eq!(piece as usize, index, "{piece:?} is out of place in Piece::ALL");
        }
    }

    #[test]
    fn a_piece_declares_its_name_and_needs_exactly_the_pieces_its_luau_uses() {
        for settings in [PLAIN, DELTA] {
            for piece in Piece::ALL {
                let Text::Luau(text) = piece.text(&settings) else { continue };
                let first = text.lines().next().expect("a piece has text");
                let declared = first.strip_prefix("local function ").or_else(|| first.strip_prefix("local "));
                let declared = declared.and_then(|rest| identifiers(rest).next());
                assert_eq!(declared, Some(piece.name()), "{piece:?} starts by declaring its name");
                assert!(text.ends_with('\n'), "{piece:?} ends its last line");
                let mut used: Vec<Piece> = Piece::ALL
                    .into_iter()
                    .filter(|other| *other != piece && identifiers(&code(&text)).any(|word| word == other.name()))
                    .collect();
                let mut needs = piece.needs(&settings).to_vec();
                used.sort_by_key(|piece| *piece as usize);
                needs.sort_by_key(|piece| *piece as usize);
                assert_eq!(needs, used, "{piece:?} needs what its Luau uses, with delta {}", settings.delta);
            }
        }
    }

    #[test]
    fn only_functions_are_compiled_natively() {
        for settings in [PLAIN, DELTA] {
            for piece in Piece::ALL.into_iter().filter(|piece| piece.compile() == Compile::Native) {
                let Text::Luau(text) = piece.text(&settings) else { panic!("{piece:?} is a number, not a function") };
                assert!(text.starts_with("local function "), "{piece:?} is a function, which `@native` can mark");
            }
        }
    }

    #[test]
    fn a_native_piece_is_declared_with_the_attribute() {
        let ast = Ast::default();
        let declared = declare(&ast, Pieces::default().with(Piece::IsEmpty).with(Piece::NewStream), &PLAIN);
        let texts: Vec<&str> = declared
            .iter()
            .filter_map(|statement| match statement {
                Stmt::Verbatim(text) => Some(text.as_ref()),
                _ => None,
            })
            .collect();
        let is_empty = texts.iter().find(|text| text.contains("function IsEmpty")).expect("IsEmpty is declared");
        let new_stream = texts.iter().find(|text| text.contains("function NewStream")).expect("NewStream is declared");
        assert!(is_empty.starts_with("@native\nlocal function IsEmpty("), "{is_empty}");
        assert!(new_stream.starts_with("local function NewStream("), "{new_stream}");
    }

    #[test]
    fn a_piece_comes_after_what_it_needs() {
        for settings in [PLAIN, DELTA] {
            for piece in Piece::ALL {
                for needed in piece.needs(&settings) {
                    assert!((*needed as usize) < piece as usize, "{needed:?} is declared before {piece:?}");
                }
            }
        }
    }

    #[test]
    fn a_module_declares_the_pieces_it_used_and_what_they_need() {
        let used = Pieces::default().with(Piece::AppendTo);
        let all = used.with_needs(&PLAIN);
        let expected = [
            Piece::Header,
            Piece::HeaderBits,
            Piece::Gap,
            Piece::Sender,
            Piece::StreamInstanceLists,
            Piece::OnFull,
            Piece::IsEmpty,
            Piece::Fits,
            Piece::Full,
            Piece::AppendTo,
        ];
        let declared: Vec<Piece> = Piece::ALL.into_iter().filter(|piece| all.contains(*piece)).collect();
        assert_eq!(declared, expected);
    }
}
