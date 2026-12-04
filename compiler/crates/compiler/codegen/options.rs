//! What a module is generated as: a codec or an API, where it finds the runtime, and how it
//! keeps its functions.

use crate::schema::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Plain write and read functions with handler tables, in one file.
    Codec,
    /// An `API` table with an object per event (`Fire`, `On`, `AddMiddleware`) and per
    /// function (`Invoke`), on top of the Courier runtime: a module for each side, so a client
    /// never loads the server's code nor the server a client's.
    Api,
}

impl Mode {
    /// How many levels up from a writer's `error` the code that sent the message is: the
    /// caller of `Write*` in a codec, and the caller of `Fire` in the API.
    pub fn sender_level(self) -> u32 {
        match self {
            Mode::Codec => 2,
            Mode::Api => 3,
        }
    }
}

/// One module being generated: the codec's one file, or the API module of one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Codec,
    /// The module of the side it runs on, which sends that side's events and receives the other's.
    Api(Side),
}

impl Target {
    pub(crate) fn mode(self) -> Mode {
        match self {
            Target::Codec => Mode::Codec,
            Target::Api(_) => Mode::Api,
        }
    }

    /// Whether the module reads the frames `from` sends: a codec reads every channel, and a
    /// side's module only the other side's.
    pub(crate) fn reads(self, from: Side) -> bool {
        match self {
            Target::Codec => true,
            Target::Api(side) => side != from,
        }
    }
}

/// Where a module keeps its writer and reader functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Storage {
    /// Each in a local of its own, called directly.
    Locals,
    /// In the `WRITERS` and `READERS` tables, for a module whose functions would be more
    /// locals than Luau allows.
    Tables,
}

/// The file of an `Api` module being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiFile {
    /// `init.luau`: the public types, in front of the side's module.
    Init,
    /// `Server.luau` or `Client.luau`.
    Side,
}

/// Where an `Api` module finds the Courier runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runtime {
    /// Beside the module.
    Bundled,
    /// The value of this Luau expression.
    Expression(String),
}

/// How a module is generated.
#[derive(Debug, Clone)]
pub struct Options {
    pub mode: Mode,
    pub runtime: Runtime,
}
