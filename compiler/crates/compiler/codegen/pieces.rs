//! The runtime a module carries in its own text. Each piece declares one name the generated
//! code reads or calls, and a module declares exactly the pieces its code used, with the
//! pieces those use in turn, so it never holds a function nothing calls.
//!
//! Generated code names a piece only through `Emitter::piece` and `Emitter::call`, which
//! record it. A piece's Luau is a line here or a function in `templates/`. A number that
//! depends on the schema or mode, such as `GAP`, is a constant `local` the compiler folds into
//! its uses, and a schema with delta events gets an `AppendTo` with a few more lines (see
//! `append_to_resetting_delta`); `PieceSettings` holds what both depend on. The templates in
//! `templates/` and the writers read the stream header's words by the `HEADER_` pieces, whose
//! offsets are the constants below.

use std::borrow::Cow;

use crate::layout::{Layout, Remote};
use crate::luau::{Ast, Compile, Name, Stmt, local};

/// The byte offset of the cursor in a stream's header: the bit where the next message starts.
pub(crate) const HEADER_CURSOR: u32 = 0;
/// The byte offset of the limit in a stream's header: the bit a message may not write past.
///
/// The stored limit has two forms. A stream with no string bytes keeps `(End - END_SLACK) * 8`,
/// where only the buffer's end matters. A stream with string bytes keeps `Top * 8 - GAP`, as
/// `AppendTo` and the writers of strings store it: `GAP` is what a writer's last word, padding and
/// id may reach past the bits it checked, which would otherwise write over the bytes. `Fits` checks
/// the first form when a message adds no bytes, and the second, for the `Top` the message would
/// leave, when it does.
pub(crate) const HEADER_LIMIT: u32 = 4;
/// The byte offset of `Top` in a stream's header: the strings' bytes are written below it.
pub(crate) const HEADER_TOP: u32 = 8;
/// The byte offset of the count of instances in a stream's header.
pub(crate) const HEADER_INSTANCES: u32 = 12;
/// The byte offset of `Mark` in a stream's header: one more than the bit, counted from the
/// header's end, where the padding of the first padded list or aligned float starts; 0 if the
/// stream has none.
///
/// Measured: `buffer.len` costs four times a read.
pub(crate) const HEADER_MARK: u32 = 16;
/// The byte offset of the stream's length in its header, which only the templates read.
pub(crate) const HEADER_END: u32 = 20;
/// The bytes at a stream's end that its bits never reach, so a 32-bit word written at the last bit
/// a message may reach stays inside the buffer. `NewStream` adds them to the capacity.
pub(crate) const END_SLACK: u32 = 4;
/// The most bits one `Peek` or `AppendBits` carries (`WINDOW_BITS`).
pub(crate) const WINDOW_BITS: u32 = 25;
/// The size of a stream's header in bytes: the bits start after its last word.
pub(crate) const HEADER_BYTES: u32 = HEADER_END + 4;

/// The header words' Luau names and offsets, which the round trip harness is given as locals so
/// that it reads a stream by the same names the module does.
pub const HEADER_WORDS: [(&str, u32); 6] = [
    ("HEADER_CURSOR", HEADER_CURSOR),
    ("HEADER_LIMIT", HEADER_LIMIT),
    ("HEADER_TOP", HEADER_TOP),
    ("HEADER_INSTANCES", HEADER_INSTANCES),
    ("HEADER_MARK", HEADER_MARK),
    ("HEADER_END", HEADER_END),
];

/// The largest frame whose scratch buffer a reader keeps for the next frame. A larger frame's
/// is dropped, and the next frame makes one of its own size, so one huge frame cannot keep huge
/// memory alive. The buffer doubles as it grows, so a kept one is at most twice this: 2 MB, once
/// per module. An API module never reads a frame over `Config.MaxFrameBytes` (64 KB unless a game
/// raises it); a serializer has no such limit. The frame's length is tested, not the buffer's.
///
/// Measured in Studio: kept up to 64 KB, every larger frame paid for a new buffer, and native
/// reads of 77 KB frames of vectors took 2.1 us a message against 1.2 us with 1 MB kept.
/// `buffer.len` in place of the frame's length added 12 ns to every frame.
pub(crate) const KEPT_SCRATCH_FRAME: u32 = 1_048_576;

/// The largest staged call queue a server frame reader keeps cleared for reuse; frames with more
/// staged calls replace the staging arrays so one huge burst cannot pin large tables in memory.
pub(crate) const KEPT_STAGED_CALLS: u32 = 4096;

/// The largest staged argument array a server frame reader keeps cleared for reuse (see
/// `KEPT_STAGED_CALLS`).
pub(crate) const KEPT_STAGED_ARGS: u32 = 16384;

/// The largest byte span copied inline with unrolled 32-byte `f64` word loads/stores (`Copy32`)
/// instead of calling `buffer.copy`.
///
/// Measured (`luau --codegen -O2`): `buffer.copy` has a ~21 ns call-setup floor up to 256 B,
/// while unrolled `Copy32` + overlapping tail word is 1.1x–8.9x faster up to 160 B and ties
/// `buffer.copy` at 192 B.
pub(crate) const INLINE_COPY_MAX: u32 = 160;

/// The runtime's position of a remote's stream in a player's streams, and in the client's.
pub(crate) fn stream_position(remote: Remote) -> u32 {
    match remote {
        Remote::Reliable => 1,
        Remote::Unreliable => 2,
    }
}

/// One name of the runtime. Declared in this order, so each piece comes after the pieces it
/// needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Piece {
    Header,
    HeaderBits,
    HeaderCursor,
    HeaderLimit,
    HeaderTop,
    HeaderInstances,
    HeaderMark,
    HeaderEnd,
    EndSlack,
    Gap,
    ReadPad,
    Sender,
    Empty,
    ReadScratch,
    /// Cached byte length of `ReadScratch`, updated atomically beside every `READ_SCRATCH` write.
    ReadScratchLen,
    /// The largest frame whose scratch buffer a reader keeps (see `KEPT_SCRATCH_FRAME`).
    KeptScratchFrame,
    /// Largest byte span copied inline with `Copy32` instead of `buffer.copy` (`INLINE_COPY_MAX`).
    InlineCopyMax,
    /// Copies 32 bytes as four `f64` loads/stores (bit-exact including NaNs; inlined by Luau -O2).
    Copy32,
    StreamInstanceLists,
    DeltaSent,
    DeltaKept,
    DeltaWords,
    Forget,
    OnFull,
    NewStream,
    SetOnFull,
    IsEmpty,
    /// Takes the stream's messages out as a frame. A spare buffer of exactly the frame's length is
    /// filled in place of a new one: every byte of it is written.
    Finish,
    /// Whether `Bits` more bits and `Bytes` more string bytes fit after the cursor, by the stored
    /// limit's two forms (see `HEADER_LIMIT`).
    Fits,
    /// The bytes a stream was made to hold: what `NewStream` was given.
    StreamCapacity,
    /// The error for a message that finds the stream full and no full handler set.
    StreamFullMessage,
    /// The error for a message that cannot fit a stream even when empty; `Message` says which.
    CannotFitMessage,
    Full,
    BroadcastScratch,
    /// Makes an empty stream as long as `Like`, from a scratch stream that is reused. It measures
    /// `Like` with `buffer.len`, not the header's end, because that costs 44, past what Luau
    /// inlines (about 26).
    ///
    /// Measured: inlined into every broadcast method, it took a twentieth off `FireAll` to 16
    /// players and added more than half to a large module's bytecode.
    Broadcast,
    Overflow,
    /// The list of the Instances a stream holds, made when the stream first needs it.
    StreamInstances,
    /// Appends one stream to another. It copies a tail of up to 48 bytes in `f64` words, which
    /// keep every bit pattern, NaNs included; past that it uses `buffer.copy`.
    ///
    /// `Lead` is the bits of `From` before its `Mark`, which are shifted to `Stream`'s cursor; `Rest`
    /// is the bits after the padding that starts there, which are copied whole from the next byte
    /// boundary, `Body`, because that padding aligns them.
    ///
    /// It checks the limit's two forms (see `HEADER_LIMIT`) itself, against where the appended
    /// bits end, rather than calling `Fits`: the inlined call reads `Top` again.
    ///
    /// Measured: calling `Fits` took 3% to 5% longer, interpreted and native.
    ///
    /// Measured: `buffer.copy` took 30 ns at any size. Copied in `u32` words, 64 bytes took
    /// 60 ns, and 24 bytes 27 against 17.
    AppendTo,
    EmptyList,
    EmptyHandle,
    Handles,
    HandleFor,
    /// The most bits one `Peek` or `AppendBits` carries: what is left of a 32-bit word after the
    /// up to 7 bits of the byte the cursor is inside.
    WindowBits,
    AppendBits,
    WriteCodedSlow,
    WriteCoded,
    Peek,
    ReadCodedSlow,
    ReadCoded,
    HalfSqrt2,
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
    AsciiScratch,
    /// Cached byte length of `AsciiScratch`, updated atomically beside every `ASCII_SCRATCH` write.
    AsciiScratchLen,
    /// Each eight characters' seven bits, the first lowest, in seven bytes; the last
    /// characters, fewer than eight, in only the bytes their bits reach. Copies into
    /// `ASCII_SCRATCH` with zero-padding and packs 8 bytes at a time via 32-bit SWAR. False if
    /// any byte has its high bit set, for the caller to refuse; what was written then goes unused.
    PackAscii,
    /// Every seven bits back as a character below 128, so any bytes make ASCII. The last group
    /// is read whole too: its bytes past the text are the frame's or the `READ_PAD` zeros
    /// after it, and the characters they make are past the length. Its second word is read
    /// from the group's fourth byte, so its bit 0 is the group's bit 24.
    UnpackAscii,
    FloatBits,
    FloatToBits32,
    BitsToFloat32,
    FloatToBits64,
    BitsToFloat64,
    /// Empty tables that already have room for 2 ^ `Power` keys, made on first use and indexed by
    /// `Power`: a reader clones one for a map it knows the size of, which then takes its keys
    /// without growing. Plain array without a metatable avoids the C-metamethod check on every
    /// native lookup; `MapTemplate` inlines the fast lookup and calls `NewMapTemplate` on miss.
    MapTemplates,
    NewMapTemplate,
    MapTemplate,
    /// Scratch buffer, cached byte length (`SeenLen`, updated atomically beside `SEEN_BYTES`),
    /// and epoch counter for bounded-integer `@distinct` repeat checks. Allocated lazily on first
    /// use so schemas that never send a distinct list hold 0 bytes.
    SeenBytes,
    SeenLen,
    SeenEpoch,
    /// Flat staging arrays and replay helpers for frame-atomic server readers (`from == Side::Client`).
    /// Messages decoded from a client frame are queued here and dispatched only after the entire
    /// frame validates cleanly through EOF.
    KeptStagedCalls,
    KeptStagedArgs,
    StagedFns,
    StagedArities,
    StagedArgs,
    StagedCount,
    StagedArgCount,
    StagedBusy,
    DropStaged,
    ReplayServer,
    ReplayApi,
}

enum Text {
    Luau(Cow<'static, str>),
    Number(u32),
}

enum Body {
    Luau(&'static str),
    Number(fn(&PieceSettings) -> u32),
}

/// Everything about one piece but its text's settings: its Luau name, the pieces its Luau uses,
/// how Luau runs it, and its declaration. One row of `SPECS` per piece, in the order of `Piece`.
struct PieceSpec {
    piece: Piece,
    name: &'static str,
    /// The pieces its Luau uses, each declared before it. `AppendTo` also uses `DELTA_SENT` for
    /// a schema with delta events (`APPEND_TO_DELTA_NEEDS`).
    needs: &'static [Piece],
    /// How Luau runs the piece, if it is a function: natively when a message's writing or
    /// reading passes through it, interpreted when it only sets up a stream or reports an error.
    /// The coded count functions run only for a count past a few thousand, but are native.
    ///
    /// Measured: interpreted, a long count took five times as long to read or write (180
    /// against 37 ns).
    compile: Compile,
    body: Body,
}

const fn row(piece: Piece, name: &'static str, needs: &'static [Piece], compile: Compile, body: Body) -> PieceSpec {
    PieceSpec { piece, name, needs, compile, body }
}

/// `READ_PAD`: the bytes past a frame that a reader of its widest head may read, two words more
/// than that head, and at least four words.
pub(crate) fn read_pad(layout: &Layout) -> u32 {
    let max_words = layout.events().map(|(_, event)| layout.node(event.node).words()).max().unwrap_or(0);
    max_words.max(2) * 4 + 8
}

/// What a module's pieces depend on, from its schema and mode: the numbers of the pieces that
/// are constants, and which text of `AppendTo` it gets.
pub(crate) struct PieceSettings {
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

/// The pieces `AppendTo` uses for a schema with delta events.
const APPEND_TO_DELTA_NEEDS: &[Piece] = &[
    Piece::Header,
    Piece::HeaderBits,
    Piece::HeaderCursor,
    Piece::HeaderLimit,
    Piece::HeaderTop,
    Piece::HeaderInstances,
    Piece::HeaderMark,
    Piece::HeaderEnd,
    Piece::Gap,
    Piece::InlineCopyMax,
    Piece::Copy32,
    Piece::StreamInstanceLists,
    Piece::StreamInstances,
    Piece::DeltaSent,
    Piece::Full,
];

/// Every piece, in the order they are declared.
static SPECS: [PieceSpec; 80] = [
    row(Piece::Header, "HEADER", &[], Compile::Interpreted, Body::Number(|_| HEADER_BYTES)),
    row(
        Piece::HeaderBits,
        "HEADER_BITS",
        &[Piece::Header],
        Compile::Interpreted,
        Body::Luau(
            "local HEADER_BITS = HEADER * 8
",
        ),
    ),
    row(Piece::HeaderCursor, "HEADER_CURSOR", &[], Compile::Interpreted, Body::Number(|_| HEADER_CURSOR)),
    row(Piece::HeaderLimit, "HEADER_LIMIT", &[], Compile::Interpreted, Body::Number(|_| HEADER_LIMIT)),
    row(Piece::HeaderTop, "HEADER_TOP", &[], Compile::Interpreted, Body::Number(|_| HEADER_TOP)),
    row(Piece::HeaderInstances, "HEADER_INSTANCES", &[], Compile::Interpreted, Body::Number(|_| HEADER_INSTANCES)),
    row(Piece::HeaderMark, "HEADER_MARK", &[], Compile::Interpreted, Body::Number(|_| HEADER_MARK)),
    row(Piece::HeaderEnd, "HEADER_END", &[], Compile::Interpreted, Body::Number(|_| HEADER_END)),
    row(Piece::EndSlack, "END_SLACK", &[], Compile::Interpreted, Body::Number(|_| END_SLACK)),
    row(Piece::Gap, "GAP", &[], Compile::Interpreted, Body::Number(|settings| settings.gap)),
    row(Piece::ReadPad, "READ_PAD", &[], Compile::Interpreted, Body::Number(|settings| settings.read_pad)),
    row(Piece::Sender, "SENDER", &[], Compile::Interpreted, Body::Number(|settings| settings.sender)),
    row(Piece::Empty, "EMPTY", &[], Compile::Interpreted, Body::Luau("local EMPTY = buffer.create(0)\n")),
    row(
        Piece::ReadScratch,
        "READ_SCRATCH",
        &[],
        Compile::Interpreted,
        Body::Luau("local READ_SCRATCH = buffer.create(1024)\n"),
    ),
    row(
        Piece::ReadScratchLen,
        "READ_SCRATCH_LEN",
        &[],
        Compile::Interpreted,
        Body::Luau("local READ_SCRATCH_LEN = 1024\n"),
    ),
    row(Piece::KeptScratchFrame, "KEPT_SCRATCH_FRAME", &[], Compile::Interpreted, Body::Number(|_| KEPT_SCRATCH_FRAME)),
    row(Piece::InlineCopyMax, "INLINE_COPY_MAX", &[], Compile::Interpreted, Body::Number(|_| INLINE_COPY_MAX)),
    row(Piece::Copy32, "Copy32", &[], Compile::Native, Body::Luau(include_str!("templates/copy_32.luau"))),
    row(
        Piece::StreamInstanceLists,
        "STREAM_INSTANCES",
        &[],
        Compile::Interpreted,
        Body::Luau(
            "local STREAM_INSTANCES: { [Stream]: { any } } = setmetatable({} :: { [Stream]: { any } }, { __mode = \"k\" })
",
        ),
    ),
    // What each stream last sent of each delta event, by event name then field name.
    row(
        Piece::DeltaSent,
        "DELTA_SENT",
        &[],
        Compile::Interpreted,
        Body::Luau(
            "local DELTA_SENT: { [Stream]: { [string]: { [string]: any } } } =
	setmetatable({} :: { [Stream]: { [string]: { [string]: any } } }, { __mode = \"k\" })
",
        ),
    ),
    // What each sender's last message of each delta event held: by player on the
    // server, under `true` on a client.
    row(
        Piece::DeltaKept,
        "DELTA_KEPT",
        &[],
        Compile::Interpreted,
        Body::Luau("local DELTA_KEPT: { [any]: { [string]: { [string]: any } } } = {}\n"),
    ),
    // The words of flags a delta event's writer made for its lists that may go by item.
    row(
        Piece::DeltaWords,
        "DELTA_WORDS",
        &[],
        Compile::Interpreted,
        Body::Luau("local DELTA_WORDS: { number } = {}\n"),
    ),
    // Drops what a player that left last sent of the delta events.
    row(
        Piece::Forget,
        "Forget",
        &[Piece::DeltaKept],
        Compile::Interpreted,
        Body::Luau("local function Forget(Player: Player)\n\tDELTA_KEPT[Player] = nil\nend\n"),
    ),
    row(
        Piece::OnFull,
        "OnFull",
        &[],
        Compile::Interpreted,
        Body::Luau("local OnFull: ((Stream: Stream) -> ())? = nil\n"),
    ),
    row(
        Piece::NewStream,
        "NewStream",
        &[
            Piece::Header,
            Piece::HeaderBits,
            Piece::HeaderCursor,
            Piece::HeaderLimit,
            Piece::HeaderTop,
            Piece::HeaderInstances,
            Piece::HeaderMark,
            Piece::HeaderEnd,
            Piece::EndSlack,
        ],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/new_stream.luau")),
    ),
    row(
        Piece::SetOnFull,
        "SetOnFull",
        &[Piece::OnFull],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/set_on_full.luau")),
    ),
    row(
        Piece::IsEmpty,
        "IsEmpty",
        &[Piece::HeaderBits, Piece::HeaderCursor, Piece::HeaderTop, Piece::HeaderEnd],
        Compile::Native,
        Body::Luau(include_str!("templates/is_empty.luau")),
    ),
    row(
        Piece::Finish,
        "Finish",
        &[
            Piece::Header,
            Piece::HeaderBits,
            Piece::HeaderCursor,
            Piece::HeaderLimit,
            Piece::HeaderTop,
            Piece::HeaderInstances,
            Piece::HeaderMark,
            Piece::HeaderEnd,
            Piece::EndSlack,
            Piece::InlineCopyMax,
            Piece::Copy32,
            Piece::StreamInstanceLists,
        ],
        Compile::Native,
        Body::Luau(include_str!("templates/finish.luau")),
    ),
    row(
        Piece::Fits,
        "Fits",
        &[Piece::Gap, Piece::HeaderCursor, Piece::HeaderLimit, Piece::HeaderTop],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/fits.luau")),
    ),
    row(
        Piece::StreamCapacity,
        "StreamCapacity",
        &[Piece::Header, Piece::EndSlack],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/stream_capacity.luau")),
    ),
    row(
        Piece::StreamFullMessage,
        "StreamFullMessage",
        &[Piece::StreamCapacity],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/stream_full_message.luau")),
    ),
    row(
        Piece::CannotFitMessage,
        "CannotFitMessage",
        &[Piece::StreamCapacity],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/cannot_fit_message.luau")),
    ),
    row(
        Piece::Full,
        "Full",
        &[Piece::Sender, Piece::OnFull, Piece::IsEmpty, Piece::Fits, Piece::StreamFullMessage, Piece::CannotFitMessage],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/full.luau")),
    ),
    row(
        Piece::BroadcastScratch,
        "BROADCAST",
        &[],
        Compile::Interpreted,
        Body::Luau("local BROADCAST = buffer.create(0)\n"),
    ),
    row(
        Piece::Broadcast,
        "Broadcast",
        &[
            Piece::HeaderBits,
            Piece::HeaderCursor,
            Piece::HeaderLimit,
            Piece::HeaderTop,
            Piece::HeaderInstances,
            Piece::HeaderMark,
            Piece::EndSlack,
            Piece::StreamCapacity,
            Piece::NewStream,
            Piece::BroadcastScratch,
        ],
        Compile::Native,
        Body::Luau(include_str!("templates/broadcast.luau")),
    ),
    row(
        Piece::Overflow,
        "Overflow",
        &[Piece::Sender, Piece::OnFull, Piece::IsEmpty, Piece::StreamFullMessage, Piece::CannotFitMessage],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/overflow.luau")),
    ),
    row(
        Piece::StreamInstances,
        "StreamInstances",
        &[Piece::StreamInstanceLists],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/stream_instances.luau")),
    ),
    row(
        Piece::AppendTo,
        "AppendTo",
        &[
            Piece::Header,
            Piece::HeaderBits,
            Piece::HeaderCursor,
            Piece::HeaderLimit,
            Piece::HeaderTop,
            Piece::HeaderInstances,
            Piece::HeaderMark,
            Piece::HeaderEnd,
            Piece::Gap,
            Piece::InlineCopyMax,
            Piece::Copy32,
            Piece::StreamInstanceLists,
            Piece::StreamInstances,
            Piece::Full,
        ],
        Compile::Native,
        Body::Luau(include_str!("templates/append_to.luau")),
    ),
    row(
        Piece::EmptyList,
        "EMPTY_LIST",
        &[],
        Compile::Interpreted,
        Body::Luau("local EMPTY_LIST: { any } = table.freeze({} :: { any })\n"),
    ),
    row(
        Piece::EmptyHandle,
        "EMPTY_HANDLE",
        &[],
        Compile::Interpreted,
        Body::Luau("local EMPTY_HANDLE = InstanceHandle.new(nil)\n"),
    ),
    row(
        Piece::Handles,
        "HANDLES",
        &[],
        Compile::Interpreted,
        Body::Luau(
            "local HANDLES: { [any]: InstanceHandle } = setmetatable({} :: { [any]: InstanceHandle }, { __mode = \"k\" })
",
        ),
    ),
    row(
        Piece::HandleFor,
        "HandleFor",
        &[Piece::EmptyHandle, Piece::Handles],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/handle_for.luau")),
    ),
    row(Piece::WindowBits, "WINDOW_BITS", &[], Compile::Interpreted, Body::Number(|_| WINDOW_BITS)),
    row(Piece::AppendBits, "AppendBits", &[], Compile::Native, Body::Luau(include_str!("templates/append_bits.luau"))),
    row(
        Piece::WriteCodedSlow,
        "WriteCodedSlow",
        &[Piece::WindowBits, Piece::AppendBits],
        Compile::Native,
        Body::Luau(include_str!("templates/write_coded_slow.luau")),
    ),
    row(
        Piece::WriteCoded,
        "WriteCoded",
        &[Piece::WindowBits, Piece::AppendBits, Piece::WriteCodedSlow],
        Compile::Native,
        Body::Luau(include_str!("templates/write_coded.luau")),
    ),
    row(Piece::Peek, "Peek", &[], Compile::Native, Body::Luau(include_str!("templates/peek.luau"))),
    row(
        Piece::ReadCodedSlow,
        "ReadCodedSlow",
        &[Piece::WindowBits, Piece::Peek],
        Compile::Native,
        Body::Luau(include_str!("templates/read_coded_slow.luau")),
    ),
    row(
        Piece::ReadCoded,
        "ReadCoded",
        &[Piece::WindowBits, Piece::Peek, Piece::ReadCodedSlow],
        Compile::Native,
        Body::Luau(include_str!("templates/read_coded.luau")),
    ),
    row(
        Piece::HalfSqrt2,
        "HALF_SQRT2",
        &[],
        Compile::Interpreted,
        Body::Luau("local HALF_SQRT2 = 0.7071067811865476\n"),
    ),
    row(
        Piece::PackCFrame,
        "PackCFrame",
        &[Piece::HalfSqrt2],
        Compile::Native,
        Body::Luau(include_str!("templates/pack_cframe.luau")),
    ),
    row(
        Piece::UnpackRotation,
        "UnpackRotation",
        &[Piece::HalfSqrt2],
        Compile::Native,
        Body::Luau(include_str!("templates/unpack_rotation.luau")),
    ),
    row(Piece::PackUnit, "PackUnit", &[], Compile::Native, Body::Luau(include_str!("templates/pack_unit.luau"))),
    row(Piece::UnpackUnit, "UnpackUnit", &[], Compile::Native, Body::Luau(include_str!("templates/unpack_unit.luau"))),
    row(
        Piece::AsciiScratch,
        "ASCII_SCRATCH",
        &[],
        Compile::Interpreted,
        Body::Luau("local ASCII_SCRATCH = buffer.create(64)\n"),
    ),
    row(
        Piece::AsciiScratchLen,
        "ASCII_SCRATCH_LEN",
        &[],
        Compile::Interpreted,
        Body::Luau("local ASCII_SCRATCH_LEN = 64\n"),
    ),
    row(
        Piece::PackAscii,
        "PackAscii",
        &[Piece::AsciiScratch, Piece::AsciiScratchLen],
        Compile::Native,
        Body::Luau(include_str!("templates/pack_ascii.luau")),
    ),
    row(
        Piece::UnpackAscii,
        "UnpackAscii",
        &[Piece::AsciiScratch, Piece::AsciiScratchLen],
        Compile::Native,
        Body::Luau(include_str!("templates/unpack_ascii.luau")),
    ),
    row(
        Piece::FloatBits,
        "FLOAT_BITS",
        &[],
        Compile::Interpreted,
        Body::Luau("local FLOAT_BITS = buffer.create(12)\n"),
    ),
    row(
        Piece::FloatToBits32,
        "FloatToBits32",
        &[Piece::FloatBits],
        Compile::Native,
        Body::Luau(include_str!("templates/float_to_bits_32.luau")),
    ),
    row(
        Piece::BitsToFloat32,
        "BitsToFloat32",
        &[Piece::FloatBits],
        Compile::Native,
        Body::Luau(include_str!("templates/bits_to_float_32.luau")),
    ),
    row(
        Piece::FloatToBits64,
        "FloatToBits64",
        &[Piece::FloatBits],
        Compile::Native,
        Body::Luau(include_str!("templates/float_to_bits_64.luau")),
    ),
    row(
        Piece::BitsToFloat64,
        "BitsToFloat64",
        &[Piece::FloatBits],
        Compile::Native,
        Body::Luau(include_str!("templates/bits_to_float_64.luau")),
    ),
    row(
        Piece::MapTemplates,
        "MAP_TEMPLATES",
        &[],
        Compile::Interpreted,
        Body::Luau("local MAP_TEMPLATES: { { [any]: any } } = table.create(32)\n"),
    ),
    row(
        Piece::NewMapTemplate,
        "NewMapTemplate",
        &[Piece::MapTemplates],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/new_map_template.luau")),
    ),
    row(
        Piece::MapTemplate,
        "MapTemplate",
        &[Piece::MapTemplates, Piece::NewMapTemplate],
        Compile::Native,
        Body::Luau(include_str!("templates/map_template.luau")),
    ),
    row(Piece::SeenBytes, "SEEN_BYTES", &[], Compile::Interpreted, Body::Luau("local SEEN_BYTES = buffer.create(0)\n")),
    row(Piece::SeenLen, "SEEN_LEN", &[], Compile::Interpreted, Body::Luau("local SEEN_LEN = 0\n")),
    row(Piece::SeenEpoch, "SEEN_EPOCH", &[], Compile::Interpreted, Body::Luau("local SEEN_EPOCH = 0\n")),
    row(Piece::KeptStagedCalls, "KEPT_STAGED_CALLS", &[], Compile::Interpreted, Body::Number(|_| KEPT_STAGED_CALLS)),
    row(Piece::KeptStagedArgs, "KEPT_STAGED_ARGS", &[], Compile::Interpreted, Body::Number(|_| KEPT_STAGED_ARGS)),
    row(Piece::StagedFns, "STAGED_FNS", &[], Compile::Interpreted, Body::Luau("local STAGED_FNS: { any } = {}\n")),
    row(
        Piece::StagedArities,
        "STAGED_ARITIES",
        &[],
        Compile::Interpreted,
        Body::Luau("local STAGED_ARITIES: { number } = {}\n"),
    ),
    row(Piece::StagedArgs, "STAGED_ARGS", &[], Compile::Interpreted, Body::Luau("local STAGED_ARGS: { any } = {}\n")),
    row(Piece::StagedCount, "STAGED_COUNT", &[], Compile::Interpreted, Body::Luau("local STAGED_COUNT = 0\n")),
    row(
        Piece::StagedArgCount,
        "STAGED_ARG_COUNT",
        &[],
        Compile::Interpreted,
        Body::Luau("local STAGED_ARG_COUNT = 0\n"),
    ),
    row(Piece::StagedBusy, "STAGED_BUSY", &[], Compile::Interpreted, Body::Luau("local STAGED_BUSY = false\n")),
    row(
        Piece::DropStaged,
        "DropStaged",
        &[
            Piece::KeptStagedCalls,
            Piece::KeptStagedArgs,
            Piece::StagedFns,
            Piece::StagedArities,
            Piece::StagedArgs,
            Piece::StagedCount,
            Piece::StagedArgCount,
        ],
        Compile::Interpreted,
        Body::Luau(include_str!("templates/drop_staged.luau")),
    ),
    row(
        Piece::ReplayServer,
        "ReplayServer",
        &[
            Piece::KeptStagedCalls,
            Piece::KeptStagedArgs,
            Piece::StagedFns,
            Piece::StagedArities,
            Piece::StagedArgs,
            Piece::StagedCount,
            Piece::StagedArgCount,
            Piece::StagedBusy,
        ],
        Compile::Native,
        Body::Luau(include_str!("templates/replay_server.luau")),
    ),
    row(
        Piece::ReplayApi,
        "ReplayApi",
        &[
            Piece::KeptStagedCalls,
            Piece::KeptStagedArgs,
            Piece::StagedFns,
            Piece::StagedArities,
            Piece::StagedArgs,
            Piece::StagedCount,
            Piece::StagedArgCount,
            Piece::StagedBusy,
        ],
        Compile::Native,
        Body::Luau(include_str!("templates/replay_api.luau")),
    ),
];

// `Pieces` holds one bit for each piece.
const _: () = assert!(SPECS.len() <= u128::BITS as usize);

impl Piece {
    pub(crate) fn all() -> impl DoubleEndedIterator<Item = Piece> {
        SPECS.iter().map(|spec| spec.piece)
    }

    fn spec(self) -> &'static PieceSpec {
        &SPECS[self as usize]
    }

    pub(crate) fn name(self) -> &'static str {
        self.spec().name
    }

    fn needs(self, settings: &PieceSettings) -> &'static [Piece] {
        if self == Piece::AppendTo && settings.delta { APPEND_TO_DELTA_NEEDS } else { self.spec().needs }
    }

    fn compile(self) -> Compile {
        self.spec().compile
    }

    fn text(self, settings: &PieceSettings) -> Text {
        match self.spec().body {
            Body::Number(number) => Text::Number(number(settings)),
            Body::Luau(_) if self == Piece::AppendTo && settings.delta => {
                Text::Luau(Cow::Owned(append_to_resetting_delta()))
            }
            Body::Luau(text) => Text::Luau(Cow::Borrowed(text)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Pieces(u128);

impl Pieces {
    #[must_use]
    pub(crate) fn with(self, piece: Piece) -> Pieces {
        Pieces(self.0 | (1 << piece as u32))
    }

    pub(crate) fn contains(self, piece: Piece) -> bool {
        self.0 & (1 << piece as u32) != 0
    }

    /// True when generated code can call `OnFull` (so `SetOnFull` is reachable).
    pub(crate) fn fills_streams(self) -> bool {
        self.contains(Piece::Full) || self.contains(Piece::Overflow)
    }

    fn with_needs(self, settings: &PieceSettings) -> Pieces {
        // A piece's needs come before it, so going backwards meets a needed piece only after
        // everything that needs it.
        let mut pieces = self;
        for piece in Piece::all().rev() {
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
pub(crate) fn declare<'a>(ast: &Ast<'a>, used: Pieces, settings: &PieceSettings) -> Vec<Stmt<'a>> {
    let used = used.with_needs(settings);
    let mut out = Vec::new();
    let mut was_long = false;
    for piece in Piece::all().filter(|piece| used.contains(*piece)) {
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
        for (index, piece) in Piece::all().enumerate() {
            assert_eq!(piece as usize, index, "{piece:?} is out of place in SPECS");
        }
    }

    #[test]
    fn a_piece_declares_its_name_and_needs_exactly_the_pieces_its_luau_uses() {
        for settings in [PLAIN, DELTA] {
            for piece in Piece::all() {
                let Text::Luau(text) = piece.text(&settings) else { continue };
                let first = text.lines().next().expect("a piece has text");
                let declared = first.strip_prefix("local function ").or_else(|| first.strip_prefix("local "));
                let declared = declared.and_then(|rest| identifiers(rest).next());
                assert_eq!(declared, Some(piece.name()), "{piece:?} starts by declaring its name");
                assert!(text.ends_with('\n'), "{piece:?} ends its last line");
                let mut used: Vec<Piece> = Piece::all()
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
            for piece in Piece::all().filter(|piece| piece.compile() == Compile::Native) {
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
            for piece in Piece::all() {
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
            Piece::HeaderCursor,
            Piece::HeaderLimit,
            Piece::HeaderTop,
            Piece::HeaderInstances,
            Piece::HeaderMark,
            Piece::HeaderEnd,
            Piece::EndSlack,
            Piece::Gap,
            Piece::Sender,
            Piece::InlineCopyMax,
            Piece::Copy32,
            Piece::StreamInstanceLists,
            Piece::OnFull,
            Piece::IsEmpty,
            Piece::Fits,
            Piece::StreamCapacity,
            Piece::StreamFullMessage,
            Piece::CannotFitMessage,
            Piece::Full,
            Piece::StreamInstances,
            Piece::AppendTo,
        ];
        let declared: Vec<Piece> = Piece::all().filter(|piece| all.contains(*piece)).collect();
        assert_eq!(declared, expected);
    }
}
