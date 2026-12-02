//! The one contract every streaming decoder keeps across calls.
//!
//! - `push(&[])` returns no output and changes nothing.
//! - After any error, every later call returns that same error: a decoder
//!   never carries on from a state an error left half-updated.
//! - After a successful `finish`, more input is an error and `finish` again
//!   returns no output.
//!
//! Each decoder wraps its own `push` and `finish` in a [`Lifecycle`], so the
//! contract is written once and fuzzed for all of them.

use alloc::vec::Vec;

use crate::{Error, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    #[default]
    Open,
    Finished,
    Failed(Error),
}

impl Lifecycle {
    /// Before a `push` of `data`: `Some` is the answer without decoding.
    pub(crate) fn before_push(&self, data: &[u8], format: &'static str) -> Option<Result<Vec<u8>>> {
        match self {
            Self::Failed(error) => Some(Err(error.clone())),
            _ if data.is_empty() => Some(Ok(Vec::new())),
            Self::Finished => Some(Err(Error::malformed(
                format,
                "input was pushed after finish",
            ))),
            Self::Open => None,
        }
    }

    /// Before a `finish`: `Some` is the answer without decoding.
    pub(crate) fn before_finish(&self) -> Option<Result<Vec<u8>>> {
        match self {
            Self::Failed(error) => Some(Err(error.clone())),
            Self::Finished => Some(Ok(Vec::new())),
            Self::Open => None,
        }
    }

    /// Record a call's result, remembering an error.
    pub(crate) fn record(&mut self, result: Result<Vec<u8>>, finishing: bool) -> Result<Vec<u8>> {
        match &result {
            Err(error) => *self = Self::Failed(error.clone()),
            Ok(_) if finishing => *self = Self::Finished,
            Ok(_) => {}
        }
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use super::*;

    #[test]
    fn the_contract() {
        let mut life = Lifecycle::default();
        assert_eq!(life.before_push(&[], "x"), Some(Ok(Vec::new())));
        assert_eq!(life.before_push(&[1], "x"), None);
        assert_eq!(life.before_finish(), None);
        life.record(Ok(Vec::new()), true).unwrap();
        assert!(life.before_push(&[1], "x").unwrap().is_err());
        assert_eq!(life.before_push(&[], "x"), Some(Ok(Vec::new())));
        assert_eq!(life.before_finish(), Some(Ok(Vec::new())));

        let mut life = Lifecycle::default();
        let error = Error::malformed("x", "broken");
        assert!(life.record(Err(error.clone()), false).is_err());
        assert_eq!(life.before_push(&[1], "x"), Some(Err(error.clone())));
        assert_eq!(life.before_push(&[], "x"), Some(Err(error.clone())));
        assert_eq!(life.before_finish(), Some(Err(error)));
    }
}
