//! Raw-deflate decoding into one fixed output window, for DAPP segments
//! ([`crate::app::Encoding::Deflate`]).
//!
//! The window is the segment's whole run range, so the decoder needs no ring buffer: it reads
//! its back-references out of the bytes it has already written. A stream must fill the window
//! exactly. One that would write past it is an [`InflateError::Overrun`]; one that ends short of
//! it is an [`InflateError::Underrun`]. The decoder state is about 11 KB and holds no pointers,
//! so it can live in a static or a task's future.

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::{
    TINFL_FLAG_HAS_MORE_INPUT, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
};
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};

/// Why a deflate stream was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InflateError {
    /// The stream decodes to more bytes than the window holds.
    Overrun,
    /// The stream ended, or its input ran out, before the window was full.
    Underrun,
    /// Not a valid deflate stream, or bytes follow its end.
    Corrupt,
}

/// Where a stream stands after a [`Inflate::feed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Every byte given was consumed; the stream continues in the next input.
    NeedsInput,
    /// The stream ended with the window exactly full.
    Done,
}

/// One deflate stream's decoder.
pub struct Inflate {
    state: DecompressorOxide,
    out_pos: usize,
}

impl Inflate {
    pub fn new() -> Self {
        Self {
            state: DecompressorOxide::new(),
            out_pos: 0,
        }
    }

    /// Forget the current stream, ready for the next.
    pub fn reset(&mut self) {
        self.state.init();
        self.out_pos = 0;
    }

    /// Bytes written into the window so far.
    pub fn written(&self) -> usize {
        self.out_pos
    }

    /// Decode `input`, the stream's next bytes, into `out`, the stream's window. Every call for
    /// one stream must pass the same `out`. `last` says `input` ends the stream's bytes.
    ///
    /// After [`Progress::Done`] the stream is over: any further byte, even in a later call, is
    /// [`InflateError::Corrupt`]. A `last` call that does not reach the stream's end, an empty one
    /// after a cut at a chunk boundary included, is an [`InflateError::Underrun`].
    pub fn feed(
        &mut self,
        mut input: &[u8],
        last: bool,
        out: &mut [u8],
    ) -> Result<Progress, InflateError> {
        let more = if last { 0 } else { TINFL_FLAG_HAS_MORE_INPUT };
        let flags = TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | more;
        loop {
            let (status, read, written) =
                decompress(&mut self.state, input, out, self.out_pos, flags);
            self.out_pos += written;
            input = &input[read..];
            match status {
                TINFLStatus::Done if !input.is_empty() => return Err(InflateError::Corrupt),
                TINFLStatus::Done if self.out_pos != out.len() => {
                    return Err(InflateError::Underrun);
                }
                TINFLStatus::Done => return Ok(Progress::Done),
                TINFLStatus::NeedsMoreInput if !last && input.is_empty() => {
                    return Ok(Progress::NeedsInput);
                }
                // Input left over: decode on, unless the call made no progress at all.
                TINFLStatus::NeedsMoreInput if !last && (read | written) != 0 => {}
                TINFLStatus::NeedsMoreInput | TINFLStatus::FailedCannotMakeProgress => {
                    return Err(InflateError::Underrun);
                }
                // miniz_oxide reports a full window as `HasMoreOutput` even when the decoder is
                // only waiting for the input that holds the stream's end. A full window with
                // input left is decoded on; one call that neither reads nor writes is a
                // decoder that really needs a byte past the window. Once the input is spent, a
                // stream that is still going is told apart from an overrun by the next input.
                TINFLStatus::HasMoreOutput
                    if self.out_pos == out.len() && (read | written) != 0 && !input.is_empty() => {}
                TINFLStatus::HasMoreOutput
                    if self.out_pos == out.len() && !last && input.is_empty() =>
                {
                    return Ok(Progress::NeedsInput);
                }
                TINFLStatus::HasMoreOutput => return Err(InflateError::Overrun),
                _ => return Err(InflateError::Corrupt),
            }
        }
    }
}

impl Default for Inflate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::deflate::compress_to_vec;
    use std::vec;
    use std::vec::Vec;

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7) ^ (i >> 5)) as u8).collect()
    }

    fn run(stream: &[u8], out: &mut [u8], chunk: usize) -> Result<Progress, InflateError> {
        let mut inf = Inflate::new();
        let mut chunks = stream.chunks(chunk).peekable();
        loop {
            let c = chunks.next().unwrap_or(&[]);
            let last = chunks.peek().is_none();
            match inf.feed(c, last, out)? {
                Progress::Done => return Ok(Progress::Done),
                Progress::NeedsInput if last => unreachable!("last input never asks for more"),
                Progress::NeedsInput => {}
            }
        }
    }

    fn streams() -> Vec<Vec<u8>> {
        vec![
            vec![1u8; 40],
            vec![1u8; 1000],
            sample(70_000),
            sample(3000),
            vec![0u8; 1],
        ]
    }

    #[test]
    fn every_small_chunk_size_decodes_every_stream() {
        for raw in streams() {
            for level in [0u8, 1, 9] {
                let packed = compress_to_vec(&raw, level);
                for chunk in 1..=16 {
                    let mut out = vec![0u8; raw.len()];
                    assert_eq!(
                        run(&packed, &mut out, chunk),
                        Ok(Progress::Done),
                        "len {} level {level} chunk {chunk}",
                        raw.len()
                    );
                    assert_eq!(out, raw);
                }
            }
        }
    }

    #[test]
    fn a_real_overrun_is_refused_at_every_chunk_size() {
        for raw in streams() {
            let packed = compress_to_vec(&raw, 9);
            for chunk in 1..=16 {
                let mut out = vec![0u8; raw.len() - 1];
                assert_eq!(
                    run(&packed, &mut out, chunk),
                    Err(InflateError::Overrun),
                    "len {} chunk {chunk}",
                    raw.len()
                );
            }
        }
    }

    #[test]
    fn feeding_after_the_end_of_the_stream_is_corrupt() {
        let raw = sample(500);
        let packed = compress_to_vec(&raw, 9);
        let mut inf = Inflate::new();
        let mut out = vec![0u8; raw.len()];
        assert_eq!(inf.feed(&packed, false, &mut out), Ok(Progress::Done));
        assert_eq!(inf.feed(&[0], true, &mut out), Err(InflateError::Corrupt));
    }

    #[test]
    fn a_stream_cut_at_a_chunk_boundary_then_an_empty_last_feed_is_an_underrun() {
        let raw = sample(4096);
        let packed = compress_to_vec(&raw, 9);
        let mut out = vec![0u8; raw.len()];
        let mut inf = Inflate::new();
        let cut = packed.len() / 2;
        assert_eq!(
            inf.feed(&packed[..cut], false, &mut out),
            Ok(Progress::NeedsInput)
        );
        assert_eq!(inf.feed(&[], true, &mut out), Err(InflateError::Underrun));
    }

    #[test]
    fn the_state_is_about_what_the_module_docs_say() {
        let size = core::mem::size_of::<Inflate>();
        assert!((10_000..12_000).contains(&size), "{size}");
    }

    #[test]
    fn a_stream_fed_in_small_chunks_fills_its_window_exactly() {
        let raw = sample(70_000);
        let packed = compress_to_vec(&raw, 9);
        let mut out = vec![0u8; raw.len()];
        assert_eq!(run(&packed, &mut out, 7), Ok(Progress::Done));
        assert_eq!(out, raw);
    }

    #[test]
    fn a_stream_longer_than_its_window_is_an_overrun() {
        let raw = sample(4096);
        let packed = compress_to_vec(&raw, 9);
        let mut out = vec![0u8; raw.len() - 1];
        assert_eq!(run(&packed, &mut out, 512), Err(InflateError::Overrun));
    }

    #[test]
    fn a_stream_shorter_than_its_window_is_an_underrun() {
        let raw = sample(4096);
        let packed = compress_to_vec(&raw, 9);
        let mut out = vec![0u8; raw.len() + 1];
        assert_eq!(run(&packed, &mut out, 512), Err(InflateError::Underrun));
    }

    #[test]
    fn a_cut_stream_is_an_underrun() {
        let raw = sample(4096);
        let packed = compress_to_vec(&raw, 9);
        let mut out = vec![0u8; raw.len()];
        let cut = &packed[..packed.len() / 2];
        assert_eq!(run(cut, &mut out, 512), Err(InflateError::Underrun));
    }

    #[test]
    fn bytes_after_the_end_of_the_stream_are_corrupt() {
        let raw = sample(4096);
        let mut packed = compress_to_vec(&raw, 9);
        packed.push(0);
        let mut out = vec![0u8; raw.len()];
        assert_eq!(
            run(&packed, &mut out, packed.len()),
            Err(InflateError::Corrupt)
        );
    }

    #[test]
    fn a_reserved_block_type_is_corrupt() {
        // BFINAL = 1, BTYPE = 0b11 (reserved).
        let mut out = vec![0u8; 16];
        assert_eq!(
            run(&[0b0000_0111, 0, 0, 0], &mut out, 4),
            Err(InflateError::Corrupt)
        );
    }

    #[test]
    fn reset_starts_a_new_stream() {
        let raw = sample(1000);
        let packed = compress_to_vec(&raw, 9);
        let mut inf = Inflate::new();
        let mut out = vec![0u8; raw.len()];
        assert_eq!(inf.feed(&packed, true, &mut out), Ok(Progress::Done));
        inf.reset();
        let mut again = vec![0u8; raw.len()];
        assert_eq!(inf.feed(&packed, true, &mut again), Ok(Progress::Done));
        assert_eq!(again, raw);
        assert_eq!(inf.written(), raw.len());
    }
}
