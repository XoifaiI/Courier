//! The types the schema language names itself: `bool`, `int`, `map` and the rest, and the sized
//! integers `u8`, `i32` and so on. `BuiltInType::text` and `SizedInt`'s `Display` are the one place
//! each is spelled.
//!
//! These are names, not keywords: the lexer reads them as `Token::Name`, and the parser resolves a
//! type's name to a built-in type before it looks for a declared one.

use std::fmt;

use super::SchemaError;
use super::types::Type;

/// A built-in type with a name of its own. The sized integers are a family of names, `SizedInt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltInType {
    Bool,
    Int,
    Float,
    F32,
    F64,
    Vector,
    Vec2,
    Rotation,
    Unit,
    CFrame,
    String,
    Ascii,
    Buffer,
    Instance,
    Handle,
    Map,
}

impl BuiltInType {
    pub const ALL: [BuiltInType; 16] = [
        BuiltInType::Bool,
        BuiltInType::Int,
        BuiltInType::Float,
        BuiltInType::F32,
        BuiltInType::F64,
        BuiltInType::Vector,
        BuiltInType::Vec2,
        BuiltInType::Rotation,
        BuiltInType::Unit,
        BuiltInType::CFrame,
        BuiltInType::String,
        BuiltInType::Ascii,
        BuiltInType::Buffer,
        BuiltInType::Instance,
        BuiltInType::Handle,
        BuiltInType::Map,
    ];

    /// The type's name as it is written in a schema.
    pub fn text(self) -> &'static str {
        match self {
            BuiltInType::Bool => "bool",
            BuiltInType::Int => "int",
            BuiltInType::Float => "float",
            BuiltInType::F32 => "f32",
            BuiltInType::F64 => "f64",
            BuiltInType::Vector => "vector",
            BuiltInType::Vec2 => "vec2",
            BuiltInType::Rotation => "rotation",
            BuiltInType::Unit => "unit",
            BuiltInType::CFrame => "cframe",
            BuiltInType::String => "string",
            BuiltInType::Ascii => "ascii",
            BuiltInType::Buffer => "buffer",
            BuiltInType::Instance => "Instance",
            BuiltInType::Handle => "Handle",
            BuiltInType::Map => "map",
        }
    }

    /// The built-in type called `name`, or `None` when `name` is not one of `ALL`.
    pub fn from_text(name: &str) -> Option<BuiltInType> {
        BuiltInType::ALL.into_iter().find(|built_in| built_in.text() == name)
    }
}

impl fmt::Display for BuiltInType {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(self.text())
    }
}

/// A `u` or `i` followed by a width in bits, as in `u8` or `i32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizedInt {
    pub is_signed: bool,
    pub width: u64,
}

impl SizedInt {
    /// The widest a sized integer can be, in bits; the narrowest is 1.
    pub const MAX_WIDTH: u64 = 32;

    /// Whether the width is one a schema can use, from 1 to `MAX_WIDTH`.
    pub fn is_supported(self) -> bool {
        (1..=Self::MAX_WIDTH).contains(&self.width)
    }

    /// Reads the name as a sized integer, whatever its width. `None` if it is not one.
    pub fn parse(name: &str) -> Option<SizedInt> {
        let is_signed = match name.as_bytes().first() {
            Some(b'u') => false,
            Some(b'i') => true,
            _ => return None,
        };
        let digits = &name[1..];
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let width = digits.parse().ok()?;
        Some(SizedInt { is_signed, width })
    }

    /// The sized integer whose values run from `min` to `max`, as `to_type` gives them.
    pub(super) fn covering(min: i64, max: i64) -> SizedInt {
        let width = 64 - ((max - min) as u64).leading_zeros();
        SizedInt { is_signed: min < 0, width: u64::from(width) }
    }

    /// The integer type covering every value of `width` bits. It wraps: a value is written masked
    /// to its width.
    ///
    /// # Errors
    ///
    /// `SchemaError::IntWidth` for a width that is not supported (`is_supported`).
    pub(super) fn to_type<'s>(self) -> Result<Type<'s>, SchemaError> {
        let width = self.width;
        if !self.is_supported() {
            return Err(SchemaError::IntWidth(width));
        }
        let (min, max): (i64, i64) =
            if self.is_signed { (-(1 << (width - 1)), (1 << (width - 1)) - 1) } else { (0, (1 << width) - 1) };
        Ok(Type::Int { min, max, wraps: true })
    }
}

impl fmt::Display for SizedInt {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let prefix = if self.is_signed { 'i' } else { 'u' };
        write!(formatter, "{prefix}{}", self.width)
    }
}
