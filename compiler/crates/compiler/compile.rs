//! The whole pipeline: parse, lay out, generate.

use crate::codegen::{File, Options, generate};
use crate::schema::Schema;
use crate::{Error, layout, schema};

/// The generated files for one schema's text.
pub fn compile(source: &str, options: &Options) -> Result<Vec<File>, Error> {
    compile_schema(&schema::parse(source)?, options)
}

/// The generated files for a parsed schema, such as one merged from a folder of files.
pub fn compile_schema(schema: &Schema, options: &Options) -> Result<Vec<File>, Error> {
    let layout = layout::layout(schema)?;
    generate(schema, &layout, options)
}
