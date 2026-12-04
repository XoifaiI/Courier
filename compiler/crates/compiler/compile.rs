//! The whole pipeline: parse, lay out, generate.

use crate::codegen::{Generated, Options, generate};
use crate::schema::Schema;
use crate::{Error, layout, schema};

/// What one schema's text generates.
pub fn compile(source: &str, options: &Options) -> Result<Generated, Error> {
    compile_schema(&schema::parse(source)?, options)
}

/// What a parsed schema generates, such as one merged from a folder of files.
pub fn compile_schema(schema: &Schema, options: &Options) -> Result<Generated, Error> {
    let layout = layout::layout(schema)?;
    generate(schema, &layout, options)
}
