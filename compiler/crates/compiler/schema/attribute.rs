//! Attributes: `@name` or `@name(Number, ...)` after a field's type or an event's or function's
//! side, each stating a fact about the data the compiler then relies on. `AttributeName::text` is the
//! one place each is spelled, and `AttributeName::place` says where each may be written.

use std::fmt;

/// An attribute's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeName {
    /// A list's items go up: each at least the one before. Sent as the gaps between them.
    Sorted,
    /// No two of a list's items are equal.
    Distinct,
    /// A list of structs held as a struct of lists, one per field: `{ X = { 1, 2 }, Y = { 3, 4 } }`
    /// for `{ { X = 1, Y = 3 }, { X = 2, Y = 4 } }`. Sent on the wire as the plain list is, but read with
    /// no table per item.
    Soa,
    /// With `@soa`, turns nested structs into nested structs of lists too, allocating no table
    /// per item at any struct depth.
    Deep,
    /// A list the receiver reads lazily, one item at a time, straight from the received bytes:
    /// `{ Count = 2, Read = function(Index) ... end }`, where `Read` returns that item's fields.
    /// Only on an event's own fields, and only for items of a fixed size.
    View,
    /// A list started on a byte boundary so whole-byte items write and read directly.
    Aligned,
    /// A string that must be UTF-8: `Fire` raises an error on one that is not, and a reader
    /// that checks values refuses the frame.
    Utf8,
    /// An `f32`, `f64`, or full-precision `vector`/`vec2` that must be finite: `Fire` raises an
    /// error on NaN or infinity, and a reader that checks values refuses the frame.
    Finite,
    /// An event that sends only the fields that changed since its last message on the same
    /// stream; its receiver keeps the others. Reliable events only.
    Delta,
    /// An event whose handler runs directly on the reader thread without spawning a coroutine.
    Sync,
    /// An event that also generates `FireBatch` / `WriteBatch` to send many messages from column
    /// arrays in one tight loop with amortized stream header updates.
    Batch,
    /// An event sent far more often than others, which takes a short id: a weight of `HOT_WEIGHT`.
    Hot,
    /// An event sent far less often than others, whose id may be long: a weight of `COLD_WEIGHT`.
    Cold,
    /// How often an event is sent against one with no weight, which has 1: its id is about
    /// `log2` of that shorter.
    Weight,
}

/// What an attribute is written after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributePlace {
    /// A field's type.
    Field,
    /// An event's or function's side.
    Event,
}

impl AttributePlace {
    /// The place as an error names it.
    pub fn text(self) -> &'static str {
        match self {
            AttributePlace::Field => "a field",
            AttributePlace::Event => "an event or function",
        }
    }
}

impl AttributeName {
    pub const ALL: [AttributeName; 14] = [
        AttributeName::Sorted,
        AttributeName::Distinct,
        AttributeName::Soa,
        AttributeName::Deep,
        AttributeName::View,
        AttributeName::Aligned,
        AttributeName::Utf8,
        AttributeName::Finite,
        AttributeName::Delta,
        AttributeName::Sync,
        AttributeName::Batch,
        AttributeName::Hot,
        AttributeName::Cold,
        AttributeName::Weight,
    ];

    /// The name as written after `@`.
    pub fn text(self) -> &'static str {
        match self {
            AttributeName::Sorted => "sorted",
            AttributeName::Distinct => "distinct",
            AttributeName::Soa => "soa",
            AttributeName::Deep => "deep",
            AttributeName::View => "view",
            AttributeName::Aligned => "aligned",
            AttributeName::Utf8 => "utf8",
            AttributeName::Finite => "finite",
            AttributeName::Delta => "delta",
            AttributeName::Sync => "sync",
            AttributeName::Batch => "batch",
            AttributeName::Hot => "hot",
            AttributeName::Cold => "cold",
            AttributeName::Weight => "weight",
        }
    }

    /// What the attribute says, in one line, for completion to show.
    pub fn summary(self) -> &'static str {
        match self {
            AttributeName::Sorted => "items go up; sent as the gaps between them",
            AttributeName::Distinct => "no two items are equal",
            AttributeName::Soa => "held as a list per field, read with no table per item",
            AttributeName::Deep => "with @soa, turns nested structs into columns too",
            AttributeName::View => "read an item at a time with Read(Index)",
            AttributeName::Aligned => "starts on a byte so whole-byte items write and read directly",
            AttributeName::Utf8 => "the string must be UTF-8, or the message is refused",
            AttributeName::Finite => "the number must not be NaN or infinity, or the message is refused",
            AttributeName::Delta => "sends only the fields that changed, and of a list only its changed items",
            AttributeName::Sync => "runs the handler directly on the reader thread without spawning a coroutine",
            AttributeName::Batch => {
                "generates FireBatch / WriteBatch; fixed whole-byte events pack into one wire batch"
            }
            AttributeName::Hot => "sent often: a short id",
            AttributeName::Cold => "sent rarely: a long id",
            AttributeName::Weight => "how often it is sent, compared with an event that has no weight",
        }
    }

    /// Where the attribute may be written.
    pub fn place(self) -> AttributePlace {
        match self {
            AttributeName::Sorted
            | AttributeName::Distinct
            | AttributeName::Soa
            | AttributeName::Deep
            | AttributeName::View
            | AttributeName::Aligned
            | AttributeName::Utf8
            | AttributeName::Finite => AttributePlace::Field,
            AttributeName::Delta
            | AttributeName::Sync
            | AttributeName::Batch
            | AttributeName::Hot
            | AttributeName::Cold
            | AttributeName::Weight => AttributePlace::Event,
        }
    }

    /// How many numbers it takes in parentheses.
    pub fn arguments(self) -> usize {
        match self {
            AttributeName::Sorted
            | AttributeName::Distinct
            | AttributeName::Soa
            | AttributeName::Deep
            | AttributeName::View
            | AttributeName::Aligned
            | AttributeName::Utf8
            | AttributeName::Finite
            | AttributeName::Delta
            | AttributeName::Sync
            | AttributeName::Batch
            | AttributeName::Hot
            | AttributeName::Cold => 0,
            AttributeName::Weight => 1,
        }
    }

    /// The attribute written `name` after `@`, or `None` when there is none.
    pub fn from_text(name: &str) -> Option<AttributeName> {
        AttributeName::ALL.into_iter().find(|attribute| attribute.text() == name)
    }

    /// The attributes that may be written at `place`, quoted and joined for an error.
    pub fn allowed_at(place: AttributePlace) -> String {
        let names: Vec<String> = AttributeName::ALL
            .into_iter()
            .filter(|attribute| attribute.place() == place)
            .map(|attribute| format!("\"@{attribute}\""))
            .collect();
        names.join(", ")
    }
}

impl fmt::Display for AttributeName {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(self.text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_attribute_reads_back_from_its_text() {
        for attribute in AttributeName::ALL {
            assert_eq!(AttributeName::from_text(attribute.text()), Some(attribute));
        }
        assert_eq!(AttributeName::from_text("hot_path"), None);
    }
}
