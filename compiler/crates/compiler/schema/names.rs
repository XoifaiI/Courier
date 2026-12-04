//! Names a schema can't use, because Luau, the generated code or the schema's own built-in types
//! already do. The schema language's own keywords (`Keyword`) are not among them: only Luau's
//! are. A field may take any other name: the generated code renames a field's local whose name it
//! already uses (`luau::OwnNames`).

use super::built_in_type::{BuiltInType, SizedInt};

/// Luau's keywords. No declaration or field may take one.
pub const LUAU_KEYWORDS: [&str; 21] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
];

/// Luau's own type names and the types the generated code declares. No declaration may take
/// one.
pub const RESERVED_TYPES: [&str; 24] = [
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
    "Vector3",
    "CFrame",
    "Instance",
    "InstanceHandle",
    "Player",
];

/// Whether no declaration may take this name: a Luau keyword, a type name Luau or the
/// generated code uses, or a built-in type's name, which a type named there would always mean.
pub fn is_reserved_declaration(name: &str) -> bool {
    is_luau_keyword(name)
        || RESERVED_TYPES.contains(&name)
        || BuiltInType::from_text(name).is_some()
        || SizedInt::parse(name).is_some()
}

/// Whether `name` is one of Luau's keywords, which no field may take either.
pub fn is_luau_keyword(name: &str) -> bool {
    LUAU_KEYWORDS.contains(&name)
}
