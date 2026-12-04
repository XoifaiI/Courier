//! Index newtypes: each a position in one of the lists a `Schema` or `Layout` keeps.

/// Declares index newtypes, each with its own doc.
macro_rules! id {
    ($($(#[$attribute:meta])* $id:ident),* $(,)?) => {$(
        $(#[$attribute])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $id(pub u32);

        impl $id {
            pub fn index(self) -> usize {
                self.0 as usize
            }

            /// Appends `item` to `list` and returns its position.
            pub fn push<T>(list: &mut Vec<T>, item: T) -> Self {
                list.push(item);
                Self(list.len() as u32 - 1)
            }
        }
    )*};
}

pub(crate) use id;
