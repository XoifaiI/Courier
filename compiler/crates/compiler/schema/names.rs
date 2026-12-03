//! Names a schema can't use, because Luau or the generated code already does. The schema
//! language's own keywords (`Keyword`) are not among them: only Luau's are.

/// Luau's keywords. No declaration or field may take one.
pub const LUAU_KEYWORDS: [&str; 21] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
];

/// Luau's own type names and the types the generated code declares. No declaration may take
/// one.
pub const RESERVED_TYPES: [&str; 27] = [
    "Stream",
    "Future",
    "Middleware",
    "AddMiddleware",
    "Call",
    "Calls",
    "PickCall",
    "ServerHandlers",
    "ClientHandlers",
    "number",
    "string",
    "boolean",
    "buffer",
    "any",
    "unknown",
    "never",
    "thread",
    "vector",
    "map",
    "f32",
    "f64",
    "Vector3",
    "CFrame",
    "Instance",
    "InstanceHandle",
    "Handle",
    "Player",
];

/// Names the generated code uses for its own locals, functions and globals. Checked by
/// `is_reserved_field`, with the name shapes it also refuses.
const RESERVED_FIELDS: [&str; 59] = [
    "Stream",
    "Source",
    "Cursor",
    "Start",
    "ByteCursor",
    "Sender",
    "Byte",
    "Shift",
    "Back",
    "Handler",
    "Handlers",
    "Tag",
    "Length",
    "Valid",
    "Frame",
    "Bits",
    "Bytes",
    "Top",
    "Instances",
    "InstanceCount",
    "InstanceCursor",
    "Received",
    "Recipient",
    "Recipients",
    "Except",
    "Streams",
    "Middleware",
    "Peer",
    "Success",
    "Courier",
    "Fits",
    "Full",
    "NewStream",
    "SetOnFull",
    "IsEmpty",
    "Finish",
    "PackRotation",
    "UnpackRotation",
    "WriteCoded",
    "ReadCoded",
    "CodedBits",
    "F32Bits",
    "BitsF32",
    "F64Bits",
    "BitsF64",
    "ReadOnServer",
    "ReadOnClient",
    "bit32",
    "buffer",
    "math",
    "table",
    "typeof",
    "error",
    "Vector3",
    "CFrame",
    "setmetatable",
    "StreamInstances",
    "InstanceHandle",
    "NewHandle",
];

/// Whether no declaration may take this name: a Luau keyword, or a type name Luau or the
/// generated code uses.
pub fn is_reserved_declaration(name: &str) -> bool {
    is_luau_keyword(name) || RESERVED_TYPES.contains(&name)
}

/// Whether `name` is one of Luau's keywords, which no field may take either.
pub fn is_luau_keyword(name: &str) -> bool {
    LUAU_KEYWORDS.contains(&name)
}

/// Whether an event's or function's field may not take this name because the generated code
/// could use it: a name in `RESERVED_FIELDS`, an uppercase letter followed by digits (the shape
/// of the generated temporaries, such as `S12`), or an all-capitals constant name of three or
/// more characters or with an underscore (such as `EMPTY_HANDLE`).
pub fn is_reserved_field(name: &str) -> bool {
    let bytes = name.as_bytes();
    let is_temporary = bytes.len() > 1 && bytes[0].is_ascii_uppercase() && bytes[1..].iter().all(u8::is_ascii_digit);
    let is_capitals = bytes.iter().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_');
    let is_constant = is_capitals && (name.contains('_') || name.len() > 2);
    is_temporary || RESERVED_FIELDS.contains(&name) || is_constant
}
