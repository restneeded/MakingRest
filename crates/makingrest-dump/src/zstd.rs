//! Zstandard data of a known size, from files that are not trusted.

use ruzstd::decoding::StreamingDecoder;
use std::io::Read;

pub(crate) const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// The window that every Zstandard decoder should have at least, by RFC 8878.
const MIN_WINDOW: usize = 8 * 1024 * 1024;

/// What `data` is when decompressed, if it is one whole frame of exactly `size` bytes and
/// nothing else. Never holds much more than `size`, which the caller must have checked.
pub(crate) fn decompress(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut rest = data;
    let window = size.max(MIN_WINDOW) as u64;
    let mut decoder = StreamingDecoder::new_with_max_window_size(&mut rest, window).ok()?;
    let mut out = Vec::new();
    (&mut decoder)
        .take(size as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    let frame = decoder.into_frame_decoder();
    let sum = frame.get_checksum_from_data();
    let is_whole = out.len() == size
        && frame.is_finished()
        && (sum.is_none() || sum == frame.get_calculated_checksum())
        && rest.is_empty();
    is_whole.then_some(out)
}
