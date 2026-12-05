//! Warnings: what lays out but may not work as meant. An unreliable event whose message can
//! outgrow the runtime's unreliable stream is one: the runtime refuses, with an error, a message
//! that does not fit an empty stream.

use courier_compiler::layout::{Layout, MaxSize};
use courier_compiler::schema::{Role, Schema};

use crate::declarations::{UnitToken, declared_name_token};
use crate::source::FileTokens;

/// The bytes an unreliable stream holds unless a game sets `Config.UnreliableCapacity` in the
/// runtime (`src/init.luau`) otherwise.
const UNRELIABLE_CAPACITY: u64 = 900;

/// The warning for an unreliable message that can take `size`, if it can outgrow the stream.
fn capacity_warning(size: MaxSize) -> Option<String> {
    let start = match size {
        MaxSize::Bytes(bytes) if bytes > UNRELIABLE_CAPACITY => format!("a message can take up to {bytes} bytes"),
        MaxSize::Unbounded => "a list, map or text with no bound lets a message take any number of bytes".to_string(),
        MaxSize::Bytes(_) | MaxSize::Unknown => return None,
    };
    Some(format!(
        "{start}, more than the {UNRELIABLE_CAPACITY} an unreliable stream holds unless \
         `Config.UnreliableCapacity` is raised; sending one that does not fit is an error. Bound its \
         fields more tightly, or make the event reliable"
    ))
}

/// A warning, and the name of the declaration it is about.
pub(crate) struct Warning {
    pub(crate) at: UnitToken,
    pub(crate) message: String,
}

/// The unit's warnings.
pub(crate) fn warnings(tokens: &[FileTokens], schema: &Schema, layout: &Layout) -> Vec<Warning> {
    let mut found = Vec::new();
    for (_, message) in layout.events() {
        let event = &schema.events[message.event];
        if event.is_reliable() {
            continue;
        }
        let Some(warning) = capacity_warning(layout.max_size(message.node)) else { continue };
        let name = match event.role {
            Role::Message => &event.name,
            Role::Request(id) | Role::Reply(id) => &schema.function(id).name,
        };
        let Some(at) = declared_name_token(tokens, name) else { continue };
        found.push(Warning { at, message: warning });
    }
    found
}

#[cfg(test)]
mod tests {
    use courier_compiler::schema::SourceFile;
    use lsp_types::{DiagnosticSeverity, Position};

    use super::*;
    use crate::diagnose_unit;

    /// The warnings of a schema of one file, as their starts and messages.
    fn warned(text: &str) -> Vec<(Position, String)> {
        let mut files = diagnose_unit(&[SourceFile { name: "A.courier", text }]);
        let found = files.remove(0);
        assert!(found.iter().all(|diagnostic| diagnostic.severity == Some(DiagnosticSeverity::WARNING)));
        found.into_iter().map(|diagnostic| (diagnostic.range.start, diagnostic.message)).collect()
    }

    #[test]
    fn an_unreliable_event_that_can_outgrow_its_stream_is_warned_of() {
        let found = warned("event Big from Server unreliable { Data: buffer(..1000) }");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, Position::new(0, 6), "at the event's name");
        // A 10 bit length in 2 bytes, then the 1000 bytes.
        assert!(found[0].1.starts_with("a message can take up to 1002 bytes,"), "{}", found[0].1);
        let found = warned("event Chat from Client unreliable { Text: string }");
        assert!(found[0].1.starts_with("a list, map or text with no bound"), "{}", found[0].1);
    }

    #[test]
    fn a_message_of_exactly_the_capacity_fits() {
        // A 10 bit length in 2 bytes, then the bytes: 900 in all, then 901.
        assert!(warned("event Full from Server unreliable { Data: buffer(..898) }").is_empty());
        assert_eq!(warned("event Over from Server unreliable { Data: buffer(..899) }").len(), 1);
    }

    #[test]
    fn a_message_that_fits_or_a_reliable_one_is_not_warned_of() {
        assert!(warned("event Small from Server unreliable { Data: buffer(..800) }").is_empty());
        assert!(warned("event Big from Server { Data: buffer(..1000), Text: string }").is_empty());
        assert!(
            warned("event Gaps from Server unreliable { Ids: u16[..300] @sorted }").is_empty(),
            "a sorted list has no known most"
        );
    }

    #[test]
    fn the_capacity_is_the_runtimes_default() {
        let runtime = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../src/init.luau"));
        assert!(runtime.contains(&format!("\tUnreliableCapacity = {UNRELIABLE_CAPACITY},\n")));
    }
}
