//! The Luau globals and library functions, and the Roblox datatype members, that generated
//! code uses, spelled as they are printed: `typeof`, `buffer.readu8`, `Vector3.new`.
//! `OwnNames` keeps the module's own names clear of the first part of each (`buffer`, `bit32`).

pub const BAND: &str = "bit32.band";
pub const BOR: &str = "bit32.bor";
pub const BTEST: &str = "bit32.btest";
pub const COUNTLZ: &str = "bit32.countlz";
pub const COUNTRZ: &str = "bit32.countrz";
pub const EXTRACT: &str = "bit32.extract";
pub const LSHIFT: &str = "bit32.lshift";
pub const RSHIFT: &str = "bit32.rshift";

pub const READU8: &str = "buffer.readu8";
pub const READU16: &str = "buffer.readu16";
pub const READU32: &str = "buffer.readu32";
pub const WRITEU8: &str = "buffer.writeu8";
pub const WRITEU16: &str = "buffer.writeu16";
pub const WRITEU32: &str = "buffer.writeu32";
pub const READF32: &str = "buffer.readf32";
pub const WRITEF32: &str = "buffer.writef32";
pub const READF64: &str = "buffer.readf64";
pub const WRITEF64: &str = "buffer.writef64";
pub const READVEC: &str = "buffer.readvectorf32x3";
pub const WRITEVEC: &str = "buffer.writevectorf32x3";
pub const READVEC2: &str = "buffer.readvectorf32x2";
pub const WRITEVEC2: &str = "buffer.writevectorf32x2";
pub const READSTRING: &str = "buffer.readstring";
pub const WRITESTRING: &str = "buffer.writestring";
pub const BUFFER_COPY: &str = "buffer.copy";
pub const BUFFER_CREATE: &str = "buffer.create";
pub const BUFFER_FILL: &str = "buffer.fill";
pub const BUFFER_LEN: &str = "buffer.len";

pub const ABS: &str = "math.abs";
pub const FLOOR: &str = "math.floor";
pub const MAX: &str = "math.max";
pub const MIN: &str = "math.min";

pub const TABLE_CREATE: &str = "table.create";
pub const TABLE_PACK: &str = "table.pack";
pub const TABLE_UNPACK: &str = "table.unpack";
/// `string.len` is used rather than `#`.
///
/// Measured: Bench's 500 strings wrote 9.7% slower natively with `#`, and 4% faster
/// interpreted.
pub const STRING_LEN: &str = "string.len";
pub const TABLE_CLONE: &str = "table.clone";
pub const UTF8_LEN: &str = "utf8.len";

pub const TYPEOF: &str = "typeof";
pub const ERROR: &str = "error";
pub const REQUIRE: &str = "require";
pub const VECTOR3_NEW: &str = "Vector3.new";
