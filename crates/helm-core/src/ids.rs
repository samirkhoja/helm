use std::fmt;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

macro_rules! ulid_id {
    ($(#[$attr:meta])* $name:ident) => {
        $(#[$attr])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Ulid);

        impl $name {
            pub fn new() -> Self {
                Self(Ulid::generate())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        /// Reads the id back from its `Display` form.
        impl std::str::FromStr for $name {
            type Err = ulid::DecodeError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Ulid::from_string(text).map(Self)
            }
        }
    };
}

ulid_id!(
    /// Identifies a project (a repository or plain folder the user opened).
    ProjectId
);
ulid_id!(
    /// Identifies a chat thread bound to one agent session.
    ThreadId
);
ulid_id!(
    /// Identifies a swarm: several agent threads working toward one goal.
    SwarmId
);

#[cfg(test)]
mod tests {
    use super::ThreadId;

    #[test]
    fn an_id_reads_back_from_its_text() {
        let id = ThreadId::new();
        assert_eq!(id.to_string().parse::<ThreadId>().ok(), Some(id));
        assert!("not an id".parse::<ThreadId>().is_err());
    }
}
