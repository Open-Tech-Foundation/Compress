//! What every streaming decoder does the same way: the contract it keeps
//! across calls, and the three calls themselves.
//!
//! - `push(&[])` changes nothing, and returns nothing that is not left over
//!   from a `decode_into` that ran out of room.
//! - After any error, every later call returns that same error: a decoder
//!   never carries on from a state an error left half-updated.
//! - After a successful `finish`, more input is an error and `finish` again
//!   returns no output.
//! - `decode_into` hands over the same bytes as `push` and `finish`, however
//!   the input and the output are cut. An error waits until all the output
//!   that came before it has been handed over.
//!
//! Each decoder implements [`Stream`], and its public calls go through
//! [`push`], [`finish`] and [`decode_into`], so the contract is written once
//! and fuzzed for all of them.

use alloc::vec::Vec;

use crate::{Error, Progress, Result, Status};

/// How much output `push` has a decoder produce before collecting it, and
/// the most any call asks for at once.
pub(crate) const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    #[default]
    Open,
    /// Failed, but there may be output from before that to hand over.
    Failing(Error),
    Finished,
    Failed(Error),
}

/// What a decoder has come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// It has used all its input, and can do no more without another byte.
    Hungry,
    /// It may do more with what it has.
    Working,
    /// The stream is over, and what follows it is not part of it.
    #[cfg_attr(
        not(any(feature = "deflate", feature = "brotli")),
        allow(dead_code, reason = "the other formats may always go on")
    )]
    Ended,
}

/// A streaming decoder, as [`push`], [`finish`] and [`decode_into`] drive it.
pub(crate) trait Stream {
    /// The format's tag in errors.
    const FORMAT: &'static str;

    fn life(&mut self) -> &mut Lifecycle;

    /// Output not handed over yet, or the first part of it: empty only when
    /// there is none.
    fn held(&self) -> &[u8];

    /// The first `count` bytes of what `held` returns have been handed over.
    fn release(&mut self, count: usize);

    /// Decode from `input` until it is used up, or about `want` bytes are
    /// held, or at any point before; with one block or symbol more if that is
    /// how the format comes. Called only when nothing is held. Returns how
    /// much input was used, which is all of it if [`Stage::Hungry`].
    fn advance(&mut self, input: &[u8], want: usize) -> Result<(usize, Stage)>;

    /// The input is over: an error if the stream is not.
    fn end(&mut self) -> Result<()>;
}

/// Decode all of `input` and return what it decodes to.
pub(crate) fn push<S: Stream>(stream: &mut S, input: &[u8]) -> Result<Vec<u8>> {
    match stream.life() {
        Lifecycle::Failed(error) | Lifecycle::Failing(error) => return Err(error.clone()),
        Lifecycle::Finished if input.is_empty() => return Ok(Vec::new()),
        Lifecycle::Finished => {
            return Err(Error::usage(S::FORMAT, "input was pushed after finish"));
        }
        Lifecycle::Open => {}
    }
    let mut out = Vec::new();
    let result = collect(stream, input, &mut out);
    record(stream, result)?;
    Ok(out)
}

/// Declare the input over, and return what is left of the output.
pub(crate) fn finish<S: Stream>(stream: &mut S) -> Result<Vec<u8>> {
    match stream.life() {
        Lifecycle::Failed(error) | Lifecycle::Failing(error) => return Err(error.clone()),
        Lifecycle::Finished => return Ok(Vec::new()),
        Lifecycle::Open => {}
    }
    let mut out = Vec::new();
    let result = collect(stream, &[], &mut out).and_then(|()| stream.end());
    record(stream, result)?;
    *stream.life() = Lifecycle::Finished;
    Ok(out)
}

fn collect<S: Stream>(stream: &mut S, mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
    loop {
        loop {
            let held = stream.held();
            let count = held.len();
            if count == 0 {
                break;
            }
            out.extend_from_slice(held);
            stream.release(count);
        }
        let (used, stage) = stream.advance(input, CHUNK)?;
        input = input.get(used..).unwrap_or(&[]);
        if stage != Stage::Working && stream.held().is_empty() {
            return Ok(());
        }
    }
}

/// Remember an error.
fn record<S: Stream>(stream: &mut S, result: Result<()>) -> Result<()> {
    if let Err(error) = &result {
        *stream.life() = Lifecycle::Failed(error.clone());
    }
    result
}

/// Decode from `input` until `output` is full or there is nothing more to do.
pub(crate) fn decode_into<S: Stream>(
    stream: &mut S,
    input: &[u8],
    output: &mut [u8],
) -> Result<Progress> {
    match stream.life() {
        Lifecycle::Failed(error) => return Err(error.clone()),
        Lifecycle::Finished if !input.is_empty() => {
            return Err(Error::usage(S::FORMAT, "input was pushed after finish"));
        }
        Lifecycle::Finished => {
            return Ok(Progress {
                consumed: 0,
                produced: 0,
                status: Status::Finished,
            });
        }
        Lifecycle::Open | Lifecycle::Failing(_) => {}
    }
    let mut consumed = 0;
    let mut produced = 0;
    let mut stage = Stage::Working;
    let status = loop {
        let held = stream.held();
        if !held.is_empty() {
            let room = output.get_mut(produced..).unwrap_or(&mut []);
            let count = held.len().min(room.len());
            if count == 0 {
                break Status::NeedsOutput;
            }
            if let (Some(to), Some(from)) = (room.get_mut(..count), held.get(..count)) {
                to.copy_from_slice(from);
            }
            stream.release(count);
            produced += count;
            continue;
        }
        if let Lifecycle::Failing(error) = stream.life() {
            // What came before the error first, and then the error.
            if produced > 0 {
                break Status::NeedsOutput;
            }
            let error = error.clone();
            *stream.life() = Lifecycle::Failed(error.clone());
            return Err(error);
        }
        match stage {
            Stage::Hungry => break Status::NeedsInput,
            Stage::Ended => break Status::Finished,
            Stage::Working => {}
        }
        // With no room left this still decodes on, to the next byte of
        // output: only then is it known that there is one.
        let want = (output.len() - produced).clamp(1, CHUNK);
        match stream.advance(input.get(consumed..).unwrap_or(&[]), want) {
            Ok((used, next)) => {
                consumed += used;
                stage = next;
            }
            Err(error) => *stream.life() = Lifecycle::Failing(error),
        }
    };
    Ok(Progress {
        consumed,
        produced,
        status,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use super::*;
    use alloc::vec;

    /// Doubles each byte, two at a time; 0 ends the stream and 255 is bad.
    #[derive(Default)]
    struct Doubler {
        life: Lifecycle,
        held: Vec<u8>,
        ended: bool,
    }

    impl Stream for Doubler {
        const FORMAT: &'static str = "test";

        fn life(&mut self) -> &mut Lifecycle {
            &mut self.life
        }

        fn held(&self) -> &[u8] {
            // In parts, as a ring has it.
            self.held.get(..3).unwrap_or(&self.held)
        }

        fn release(&mut self, count: usize) {
            self.held.drain(..count);
        }

        fn advance(&mut self, input: &[u8], _: usize) -> Result<(usize, Stage)> {
            assert!(self.held.is_empty());
            for (i, &byte) in input.iter().enumerate() {
                match byte {
                    _ if self.ended => return Ok((0, Stage::Ended)),
                    0 => self.ended = true,
                    255 => return Err(Error::malformed("test", "bad")),
                    _ => self.held.extend([byte, byte]),
                }
                if self.ended {
                    return Ok((i + 1, Stage::Ended));
                }
                if i == 1 {
                    return Ok((2, Stage::Working));
                }
            }
            let stage = if self.ended {
                Stage::Ended
            } else {
                Stage::Hungry
            };
            Ok((input.len(), stage))
        }

        fn end(&mut self) -> Result<()> {
            if self.ended {
                Ok(())
            } else {
                Err(Error::truncated("test", "cut"))
            }
        }
    }

    fn progress(consumed: usize, produced: usize, status: Status) -> Progress {
        Progress {
            consumed,
            produced,
            status,
        }
    }

    #[test]
    fn errors_are_sticky_and_finish_is_final() {
        let mut stream = Doubler::default();
        assert_eq!(push(&mut stream, &[1, 2, 3]).unwrap(), [1, 1, 2, 2, 3, 3]);
        assert_eq!(push(&mut stream, &[]).unwrap(), []);
        let error = push(&mut stream, &[4, 255]).unwrap_err();
        assert_eq!(push(&mut stream, &[]).unwrap_err(), error);
        assert_eq!(finish(&mut stream).unwrap_err(), error);
        assert_eq!(
            decode_into(&mut stream, &[1], &mut [0; 9]).unwrap_err(),
            error
        );

        let mut stream = Doubler::default();
        push(&mut stream, &[7, 0]).unwrap();
        assert_eq!(finish(&mut stream).unwrap(), []);
        assert_eq!(finish(&mut stream).unwrap(), []);
        assert_eq!(push(&mut stream, &[]).unwrap(), []);
        assert!(push(&mut stream, &[1]).is_err());
        assert!(decode_into(&mut stream, &[1], &mut []).is_err());
        // The refusals did not fail the finished stream.
        assert_eq!(
            decode_into(&mut stream, &[], &mut []).unwrap(),
            progress(0, 0, Status::Finished)
        );
    }

    #[test]
    fn output_stops_where_the_room_does() {
        let mut stream = Doubler::default();
        let mut out = [0; 3];
        assert_eq!(
            decode_into(&mut stream, &[1, 2, 3], &mut out).unwrap(),
            progress(2, 3, Status::NeedsOutput)
        );
        assert_eq!(out, [1, 1, 2]);
        // No room at all: nothing is lost or used.
        assert_eq!(
            decode_into(&mut stream, &[3], &mut []).unwrap(),
            progress(0, 0, Status::NeedsOutput)
        );
        // What is held also comes out of a push, before what it decodes.
        assert_eq!(push(&mut stream, &[3]).unwrap(), [2, 3, 3]);
        // Exactly enough room for the last of it: known to be the last.
        let mut out = [0; 2];
        assert_eq!(
            decode_into(&mut stream, &[4, 0, 9], &mut out).unwrap(),
            progress(2, 2, Status::Finished)
        );
        assert_eq!(out, [4, 4]);
        assert_eq!(finish(&mut stream).unwrap(), vec![0; 0]);
    }

    #[test]
    fn an_error_waits_for_the_output_before_it() {
        let mut stream = Doubler::default();
        let mut out = [0; 3];
        let first = decode_into(&mut stream, &[1, 2, 255], &mut out).unwrap();
        assert_eq!(first, progress(2, 3, Status::NeedsOutput));
        let second = decode_into(&mut stream, &[255], &mut out).unwrap();
        assert_eq!((second.produced, second.status), (1, Status::NeedsOutput));
        assert!(decode_into(&mut stream, &[], &mut out).is_err());
        assert!(finish(&mut stream).is_err());
    }
}
