//! Names a schema can't use, because Luau or the generated code already does. The schema
//! language's own keywords (`Keyword`) are not among them: only Luau's are. A field may take
//! any other name: the generated code renames a field's local whose name it already uses
//! (`luau::OwnNames`).

/// Luau's keywords. No declaration or field may take one.
pub const LUAU_KEYWORDS: [&str; 21] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
];

/// Luau's own type names and the types the generated code declares. No declaration may take
/// one.
pub const RESERVED_TYPES: [&str; 30] = [
    "Api",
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
    "unit",
    "ascii",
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

/// Whether no declaration may take this name: a Luau keyword, or a type name Luau or the
/// generated code uses.
pub fn is_reserved_declaration(name: &str) -> bool {
    is_luau_keyword(name) || RESERVED_TYPES.contains(&name)
}

/// Whether `name` is one of Luau's keywords, which no field may take either.
pub fn is_luau_keyword(name: &str) -> bool {
    LUAU_KEYWORDS.contains(&name)
}
