//! The runtime a module carries in its own text. Each piece declares one name the generated
//! code reads or calls, and a module declares exactly the pieces its code used, with the
//! pieces those use in turn, so it never holds a function nothing calls.
//!
//! Generated code names a piece only through `Emitter::piece` and `Emitter::call`, which
//! record it. A piece's Luau is in `templates/`, written once; a number that depends on the
//! schema or mode, such as `GAP`, is a constant `local` the compiler folds into its uses.

use std::borrow::Cow;

use crate::luau::{Ast, Compile, Name, Stmt};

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
    Forget,
    OnFull,
    NewStream,
    SetOnFull,
    IsEmpty,
    Finish,
    Fits,
    Full,
    BroadcastScratch,
    /// Measures with `buffer.len`, not the header's end, which keeps its cost (44) past what
    /// Luau inlines (about 26). Inlined into every broadcast method, it took a twentieth off
    /// `FireAll` to 16 players and added more than half to a large module's bytecode.
    Broadcast,
    Overflow,
    /// Copies a tail of up to 48 bytes in `f64` words, which keep every bit pattern, NaNs
    /// included; past that `buffer.copy` (30 ns at any size) is faster. Copied in `u32` words,
    /// 64 bytes took 60 ns, and 24 bytes 27 against 17.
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
    StringScratch,
    HalfSqrt2,
    Sqrt2,
    PackCFrame,
    UnpackRotation,
    PackUnit,
    UnpackUnit,
    PackAscii,
    AsciiScratch,
    UnpackAscii,
    FloatBits,
    F32Bits,
    BitsF32,
    F64Bits,
    BitsF64,
    MapTemplates,
}

/// How a piece is declared.
enum Text {
    Luau(Cow<'static, str>),
    /// A constant `local` of this number.
    Number(u32),
}

impl Piece {
    /// Every piece, in the order they are declared.
    pub const ALL: [Piece; 47] = [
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
        Piece::StringScratch,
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
            Piece::StringScratch => "STRING_SCRATCH",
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
        }
    }

    /// The pieces this one's Luau uses, each declared before it.
    fn needs(self) -> &'static [Piece] {
        match self {
            Piece::NewStream => &[Piece::Header, Piece::HeaderBits],
            Piece::SetOnFull => &[Piece::OnFull],
            Piece::IsEmpty => &[Piece::HeaderBits],
            Piece::Finish => &[Piece::Header, Piece::HeaderBits, Piece::StreamInstanceLists],
            Piece::Fits => &[Piece::Gap],
            Piece::Full => &[Piece::Header, Piece::Sender, Piece::OnFull, Piece::IsEmpty, Piece::Fits],
            Piece::Broadcast => &[Piece::Header, Piece::HeaderBits, Piece::NewStream, Piece::BroadcastScratch],
            Piece::Overflow => &[Piece::Header, Piece::Sender, Piece::OnFull, Piece::IsEmpty],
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
            | Piece::OnFull
            | Piece::BroadcastScratch
            | Piece::EmptyList
            | Piece::EmptyHandle
            | Piece::Handles
            | Piece::AppendBits
            | Piece::Peek
            | Piece::StringScratch
            | Piece::HalfSqrt2
            | Piece::Sqrt2
            | Piece::PackUnit
            | Piece::UnpackUnit
            | Piece::PackAscii
            | Piece::AsciiScratch
            | Piece::FloatBits
            | Piece::MapTemplates => &[],
        }
    }

    /// How Luau runs the piece, if it is a function: natively when a message's writing or
    /// reading passes through it, interpreted when it only sets up a stream or reports an error.
    /// The coded count functions run only for a count past a few thousand, but interpreted a
    /// long count took five times as long to read or write (180 against 37 ns).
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
            _ => Compile::Interpreted,
        }
    }

    fn text(self, numbers: &Numbers) -> Text {
        if self == Piece::AppendTo && numbers.delta {
            return Text::Luau(Cow::Owned(forgetting_sent(include_str!("templates/append_to.luau"))));
        }
        Text::Luau(Cow::Borrowed(match self {
            Piece::Gap => return Text::Number(numbers.gap),
            Piece::ReadPad => return Text::Number(numbers.read_pad),
            Piece::Sender => return Text::Number(numbers.sender),
            Piece::Header => "local HEADER = 24\n",
            Piece::HeaderBits => "local HEADER_BITS = 192\n",
            Piece::Empty => "local EMPTY = buffer.create(0)\n",
            Piece::ReadScratch => "local READ_SCRATCH = buffer.create(1024)\n",
            Piece::StreamInstanceLists => {
                "local STREAM_INSTANCES: { [Stream]: { any } } = setmetatable({}, { __mode = \"k\" }) :: any\n"
            }
            // What each stream last sent of each delta event, by event name then field name.
            Piece::DeltaSent => {
                "local DELTA_SENT: { [Stream]: { [string]: { [string]: any } } } = setmetatable({}, { __mode = \"k\" }) :: any\n"
            }
            // What each sender's last message of each delta event held: by player on the
            // server, under `true` on a client.
            Piece::DeltaKept => "local DELTA_KEPT: { [any]: { [string]: { [string]: any } } } = {}\n",
            // Drops what a player that left last sent of the delta events.
            Piece::Forget => "local function Forget(Player: any)\n\tDELTA_KEPT[Player] = nil\nend\n",
            Piece::OnFull => "local OnFull: ((Stream: Stream) -> ())? = nil\n",
            Piece::NewStream => include_str!("templates/new_stream.luau"),
            Piece::SetOnFull => include_str!("templates/set_on_full.luau"),
            Piece::IsEmpty => include_str!("templates/is_empty.luau"),
            Piece::Finish => include_str!("templates/finish.luau"),
            Piece::Fits => include_str!("templates/fits.luau"),
            Piece::Full => include_str!("templates/full.luau"),
            Piece::BroadcastScratch => "local BROADCAST = buffer.create(0)\n",
            Piece::Broadcast => include_str!("templates/broadcast.luau"),
            Piece::Overflow => include_str!("templates/overflow.luau"),
            Piece::AppendTo => include_str!("templates/append_to.luau"),
            Piece::EmptyList => "local EMPTY_LIST: { any } = table.freeze({} :: { any })\n",
            Piece::EmptyHandle => "local EMPTY_HANDLE = InstanceHandle.new(nil)\n",
            Piece::Handles => {
                "local HANDLES: { [any]: InstanceHandle } = setmetatable({}, { __mode = \"k\" }) :: any\n"
            }
            Piece::NewHandle => include_str!("templates/new_handle.luau"),
            Piece::StreamInstances => include_str!("templates/stream_instances.luau"),
            Piece::AppendBits => include_str!("templates/append_bits.luau"),
            Piece::WriteCoded => include_str!("templates/write_coded.luau"),
            Piece::Peek => include_str!("templates/peek.luau"),
            Piece::ReadCoded => include_str!("templates/read_coded.luau"),
            Piece::StringScratch => "local STRING_SCRATCH: { string } = {}\n",
            Piece::HalfSqrt2 => "local HALF_SQRT2 = 0.7071067811865476\n",
            Piece::Sqrt2 => "local SQRT2 = 1.4142135623730951\n",
            Piece::PackCFrame => include_str!("templates/pack_cframe.luau"),
            Piece::UnpackRotation => include_str!("templates/unpack_rotation.luau"),
            Piece::PackUnit => include_str!("templates/pack_unit.luau"),
            Piece::UnpackUnit => include_str!("templates/unpack_unit.luau"),
            Piece::PackAscii => include_str!("templates/pack_ascii.luau"),
            Piece::AsciiScratch => "local ASCII_SCRATCH = buffer.create(64)\n",
            Piece::UnpackAscii => include_str!("templates/unpack_ascii.luau"),
            Piece::FloatBits => "local FLOAT_BITS = buffer.create(8)\n",
            Piece::F32Bits => include_str!("templates/f32_bits.luau"),
            Piece::BitsF32 => include_str!("templates/bits_f32.luau"),
            Piece::F64Bits => include_str!("templates/f64_bits.luau"),
            Piece::BitsF64 => include_str!("templates/bits_f64.luau"),
            Piece::MapTemplates => include_str!("templates/map_templates.luau"),
        }))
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

    /// These pieces and every piece they need.
    fn with_needs(self) -> Pieces {
        // A piece's needs come before it, so going backwards meets a needed piece only after
        // everything that needs it.
        let mut pieces = self;
        for piece in Piece::ALL.into_iter().rev() {
            if pieces.contains(piece) {
                for needed in piece.needs() {
                    pieces = pieces.with(*needed);
                }
            }
        }
        pieces
    }
}

/// The numbers of the pieces that are constants, which depend on the schema and mode.
pub struct Numbers {
    /// `GAP`: the bits a writer may reach past its cursor, kept clear of a stream's strings.
    pub gap: u32,
    /// `READ_PAD`: the zero bytes after a frame being read, so a reader's last word stays in it.
    pub read_pad: u32,
    /// `SENDER`: how many levels up from a runtime function's `error` the sender is.
    pub sender: u32,
    /// Whether the schema has delta events, whose writers keep what each stream last sent.
    pub delta: bool,
}

/// `AppendTo` that forgets what `Stream` last sent of each delta event when `From` holds
/// delta messages: those were written against `From`'s last values, so the next ones written
/// to `Stream` are sent whole.
fn forgetting_sent(append_to: &str) -> String {
    let (first, rest) = append_to.split_once('\n').expect("AppendTo is a function");
    format!("{first}\n\tif DELTA_SENT[From] then\n\t\tDELTA_SENT[Stream] = nil\n\tend\n{rest}")
}

/// The statements that declare `used` and the pieces it needs, in order: a blank line around
/// each piece longer than a line.
pub fn declare<'a>(ast: &Ast<'a>, used: Pieces, numbers: &Numbers) -> Vec<Stmt<'a>> {
    let used = used.with_needs();
    let mut out = Vec::new();
    let mut was_long = false;
    for piece in Piece::ALL.into_iter().filter(|piece| used.contains(*piece)) {
        let (statement, long) = match piece.text(numbers) {
            Text::Luau(text) if piece.compile() == Compile::Native => {
                (Stmt::Verbatim(format!("@native\n{text}").into()), true)
            }
            Text::Luau(text) => {
                let long = text.lines().nth(1).is_some();
                (Stmt::Verbatim(text), long)
            }
            Text::Number(number) => (Stmt::Local(Name::Fixed(piece.name()), None, Some(ast.number(number))), false),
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

    const NUMBERS: Numbers = Numbers { gap: 0, read_pad: 0, sender: 0, delta: false };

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
        for piece in Piece::ALL {
            let Text::Luau(text) = piece.text(&NUMBERS) else { continue };
            let first = text.lines().next().expect("a piece has text");
            let declared = first.strip_prefix("local function ").or_else(|| first.strip_prefix("local "));
            let declared = declared.and_then(|rest| identifiers(rest).next());
            assert_eq!(declared, Some(piece.name()), "{piece:?} starts by declaring its name");
            assert!(text.ends_with('\n'), "{piece:?} ends its last line");
            let mut used: Vec<Piece> = Piece::ALL
                .into_iter()
                .filter(|other| *other != piece && identifiers(&code(&text)).any(|word| word == other.name()))
                .collect();
            let mut needs = piece.needs().to_vec();
            used.sort_by_key(|piece| *piece as usize);
            needs.sort_by_key(|piece| *piece as usize);
            assert_eq!(needs, used, "{piece:?} needs what its Luau uses");
        }
    }

    #[test]
    fn only_functions_are_compiled_natively() {
        for piece in Piece::ALL.into_iter().filter(|piece| piece.compile() == Compile::Native) {
            let Text::Luau(text) = piece.text(&NUMBERS) else { panic!("{piece:?} is a number, not a function") };
            assert!(text.starts_with("local function "), "{piece:?} is a function, which `@native` can mark");
        }
    }

    #[test]
    fn a_native_piece_is_declared_with_the_attribute() {
        let ast = Ast::default();
        let declared = declare(&ast, Pieces::default().with(Piece::IsEmpty).with(Piece::NewStream), &NUMBERS);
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
        for piece in Piece::ALL {
            for needed in piece.needs() {
                assert!((*needed as usize) < piece as usize, "{needed:?} is declared before {piece:?}");
            }
        }
    }

    #[test]
    fn a_module_declares_the_pieces_it_used_and_what_they_need() {
        let used = Pieces::default().with(Piece::AppendTo);
        let all = used.with_needs();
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
