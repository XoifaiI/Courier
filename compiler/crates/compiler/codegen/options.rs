//! What a module is generated as: a codec or an API, where it finds the runtime, and how it
//! keeps its functions. Every part of the generator reads these; none of them owns them.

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

/// Where a module keeps its writer and reader functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// Each in a local of its own, called directly.
    Locals,
    /// In the `WRITERS` and `READERS` tables, for a module whose functions would be more
    /// locals than Luau allows.
    Tables,
}

/// The file of an `Api` module being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFile {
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

#[derive(Debug, Clone)]
pub struct Options {
    pub mode: Mode,
    pub runtime: Runtime,
}
