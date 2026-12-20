//! Prints a schema back as text that parses to the same thing.

use std::fmt::{self, Write as _};

use super::attribute::AttributeName;
use super::built_in_type::{BuiltInType, SizedInt};
use super::keyword::{DeclarationKind, Keyword};
use super::types::{
    Bounds, COLD_WEIGHT, DEFAULT_WEIGHT, Declaration, Field, HOT_WEIGHT, ListForm, Role, Schema, Type, TypeId,
};

impl Schema<'_> {
    /// The schema as source text, which parses back to a schema that prints the same: the same
    /// schema, unless its source put an event or function before a type declaration: the types are
    /// numbered in the order they are first used, and the text prints the declarations first.
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out).expect("writing to a String does not fail");
        out
    }

    /// Writes the declared types in the order declared, then the events, then the functions, one
    /// declaration per line.
    fn write(&self, out: &mut String) -> fmt::Result {
        for declaration in &self.declarations {
            self.write_declaration(out, *declaration)?;
        }
        for event in self.events.iter().filter(|event| event.role == Role::Message) {
            let keyword = DeclarationKind::Event.keyword();
            write!(out, "{keyword} {} {} {}", event.name, Keyword::From, Keyword::Side(event.from))?;
            if !event.is_reliable() {
                write!(out, " {}", Keyword::Unreliable)?;
            }
            write_weight(out, event.weight)?;
            if event.is_delta() {
                write!(out, " @{}", AttributeName::Delta)?;
            }
            if event.sync {
                write!(out, " @{}", AttributeName::Sync)?;
            }
            if event.batch {
                write!(out, " @{}", AttributeName::Batch)?;
            }
            out.push(' ');
            self.write_fields(out, &event.fields)?;
            out.push('\n');
        }
        for function in &self.functions {
            let keyword = DeclarationKind::Function.keyword();
            write!(out, "{keyword} {} {} {}", function.name, Keyword::From, Keyword::Side(function.from))?;
            write_weight(out, function.weight)?;
            out.push(' ');
            self.write_fields(out, &function.arguments)?;
            out.push_str(" -> ");
            self.write_fields(out, &function.results)?;
            out.push('\n');
        }
        Ok(())
    }

    fn write_declaration(&self, out: &mut String, declaration: Declaration) -> fmt::Result {
        match declaration {
            Declaration::Enum(id) => {
                let declared = self.enumeration(id);
                let keyword = DeclarationKind::Enum.keyword();
                writeln!(out, "{keyword} {} {{ {} }}", declared.name, declared.values.join(", "))?;
            }
            Declaration::Struct(id) => {
                let declared = self.structure(id);
                write!(out, "{} {} ", DeclarationKind::Struct.keyword(), declared.name)?;
                self.write_fields(out, &declared.fields)?;
                out.push('\n');
            }
            Declaration::Union(id) => {
                let declared = self.union(id);
                write!(out, "{} {} {{ ", DeclarationKind::Union.keyword(), declared.name)?;
                for (position, variant) in declared.variants.iter().enumerate() {
                    if position > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&variant.name);
                    if !variant.fields.is_empty() {
                        out.push(' ');
                        self.write_fields(out, &variant.fields)?;
                    }
                }
                out.push_str(" }\n");
            }
        }
        Ok(())
    }

    fn write_fields(&self, out: &mut String, fields: &[Field]) -> fmt::Result {
        out.push_str("{ ");
        for (position, field) in fields.iter().enumerate() {
            if position > 0 {
                out.push_str(", ");
            }
            write!(out, "{}: ", field.name)?;
            self.write_type(out, field.ty)?;
            self.write_field_attributes(out, field.ty)?;
            if field.checks.utf8 {
                write!(out, " @{}", AttributeName::Utf8)?;
            }
            if field.checks.finite {
                write!(out, " @{}", AttributeName::Finite)?;
            }
        }
        out.push_str(" }");
        Ok(())
    }

    /// The attributes of a field's list, or of the list inside its optional.
    fn write_field_attributes(&self, out: &mut String, ty: TypeId) -> fmt::Result {
        let list = match self.ty(ty) {
            Type::Optional(inner) => *inner,
            _ => ty,
        };
        if let Type::Array { form, .. } = *self.ty(list) {
            match form {
                ListForm::Plain { distinct, aligned } => {
                    if distinct {
                        write!(out, " @{}", AttributeName::Distinct)?;
                    }
                    if aligned {
                        write!(out, " @{}", AttributeName::Aligned)?;
                    }
                }
                ListForm::Sorted { distinct } => {
                    write!(out, " @{}", AttributeName::Sorted)?;
                    if distinct {
                        write!(out, " @{}", AttributeName::Distinct)?;
                    }
                }
                ListForm::Columns { deep, aligned } => {
                    write!(out, " @{}", AttributeName::Soa)?;
                    if deep {
                        write!(out, " @{}", AttributeName::Deep)?;
                    }
                    if aligned {
                        write!(out, " @{}", AttributeName::Aligned)?;
                    }
                }
                ListForm::View => write!(out, " @{}", AttributeName::View)?,
            }
        }
        Ok(())
    }

    /// Writes a type as the schema language spells it, without a field's attributes.
    fn write_type(&self, out: &mut String, ty: TypeId) -> fmt::Result {
        match self.ty(ty) {
            Type::Bool => write!(out, "{}", BuiltInType::Bool)?,
            // A wrapping int covers all of its bits: `u8`, `i16`.
            Type::Int { min, max, wraps: true } => write!(out, "{}", SizedInt::covering(*min, *max))?,
            Type::Int { min, max, wraps: false } => write!(out, "{}({min}..{max})", BuiltInType::Int)?,
            Type::Float { min, max, step } => write!(out, "{}({min}..{max}, {step})", BuiltInType::Float)?,
            Type::Vector { min, max, step } => write!(out, "{}({min}..{max}, {step})", BuiltInType::Vector)?,
            Type::Vec2 { min, max, step } => write!(out, "{}({min}..{max}, {step})", BuiltInType::Vec2)?,
            Type::Real { wide: true } => write!(out, "{}", BuiltInType::F64)?,
            Type::Real { wide: false } => write!(out, "{}", BuiltInType::F32)?,
            Type::RealVector => write!(out, "{}", BuiltInType::Vector)?,
            Type::RealVec2 => write!(out, "{}", BuiltInType::Vec2)?,
            Type::Map { key, value, bounds } => {
                write!(out, "{}(", BuiltInType::Map)?;
                self.write_type(out, *key)?;
                out.push_str(", ");
                self.write_type(out, *value)?;
                if bounds.is_bounded() {
                    write!(out, ", {}", BoundsText(*bounds))?;
                }
                out.push(')');
            }
            Type::Rotation { degrees } => write!(out, "{}({degrees})", BuiltInType::Rotation)?,
            Type::Unit { degrees } => write!(out, "{}({degrees})", BuiltInType::Unit)?,
            Type::CFrame { min, max, step, degrees } => {
                write!(out, "{}({min}..{max}, {step}, {degrees})", BuiltInType::CFrame)?;
            }
            Type::Enum(id) => out.push_str(&self.enumeration(*id).name),
            Type::Struct(id) => out.push_str(&self.structure(*id).name),
            Type::Union(id) => out.push_str(&self.union(*id).name),
            Type::Optional(inner) => {
                self.write_type(out, *inner)?;
                out.push('?');
            }
            Type::Array { element, bounds, .. } => {
                self.write_type(out, *element)?;
                write!(out, "[{}]", BoundsText(*bounds))?;
            }
            Type::String(bounds) => write_bytes_type(out, BuiltInType::String, *bounds)?,
            Type::Ascii(bounds) => write_bytes_type(out, BuiltInType::Ascii, *bounds)?,
            Type::Buffer(bounds) => write_bytes_type(out, BuiltInType::Buffer, *bounds)?,
            Type::Instance { class: Some(class) } => write!(out, "{}({class})", BuiltInType::Instance)?,
            Type::Instance { class: None } => write!(out, "{}", BuiltInType::Instance)?,
            Type::Handle => write!(out, "{}", BuiltInType::Handle)?,
        }
        Ok(())
    }
}

/// An event's or function's weight as its attribute, or nothing for the default.
fn write_weight(out: &mut String, weight: f64) -> fmt::Result {
    if weight == HOT_WEIGHT {
        write!(out, " @{}", AttributeName::Hot)
    } else if weight == COLD_WEIGHT {
        write!(out, " @{}", AttributeName::Cold)
    } else if weight != DEFAULT_WEIGHT {
        write!(out, " @{}({weight})", AttributeName::Weight)
    } else {
        Ok(())
    }
}

/// `string`, `ascii` or `buffer`, with its length bounds if it has a maximum.
fn write_bytes_type(out: &mut String, built_in: BuiltInType, bounds: Bounds) -> fmt::Result {
    write!(out, "{built_in}")?;
    if bounds.is_bounded() {
        write!(out, "({})", BoundsText(bounds))?;
    }
    Ok(())
}

/// Count bounds as written inside `[]` or `()`: `4`, `..4` or `2..4`; nothing when unbounded.
struct BoundsText(Bounds);

impl fmt::Display for BoundsText {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            Bounds::Unbounded => Ok(()),
            Bounds::Within { min, max } if min == max => write!(formatter, "{max}"),
            Bounds::Within { min: 0, max } => write!(formatter, "..{max}"),
            Bounds::Within { min, max } => write!(formatter, "{min}..{max}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::schema::parse;

    #[test]
    fn printed_schemas_parse_back_the_same() {
        let source = "enum Kind { Common, Rare }
struct Vec { X: float(-100..100, 0.01), Z: i16 }
union Shape { Circle { Radius: float(0..100, 0.5) }, Nothing }
event Inventory from Server { Owner: u32, Pos: Vec, Items: Vec[..4], Label: string(2..24), Data: buffer?, Tags: Kind[3] }
event Draw from Client unreliable { Main: Shape, Mood: Kind?, Spin: rotation(0.5), At: cframe(-10..10, 0.5, 2) }
event Picks from Client @hot { Ids: u16[..12] @sorted @distinct, Names: string[]? @distinct, Aim: unit(0.25), Moves: Vec[..9]? @soa, Seen: u8[..9] @view }
event Rare from Server unreliable @weight(0.5) @sync @batch { Code: u8, Tag: ascii(..16), Ids: u32[..4] @aligned, Pos2: vec2, Grid2: vec2(-10..10, 0.5), Deep: Vec[..4] @soa @deep }
event State from Server @hot @delta { Health: u8, At: vector, Name: string?, Items: u8[] }
event Chat from Client { Text: string(..200) @utf8, Lines: string[..4]? @distinct @utf8, Aim: vector @finite, Powers: f64[..3] @finite }
function Buy from Client { Item: int(-5..900), Part: Instance(BasePart) } -> { Granted: bool }
function Sell from Client @cold { Item: u8 } -> { Sold: bool }
";
        let schema = parse(source).expect("valid schema");
        let printed = schema.text();
        assert_eq!(printed, source);
        assert_eq!(parse(&printed).expect("printed schema parses"), schema);
    }
}
