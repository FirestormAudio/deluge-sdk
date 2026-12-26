//! Frames: `[len u8][site LEB128][Δt LEB128][payload]`, `len` counting what follows it. A writer hands over a body,
//! `[site LEB128][payload]`, and the time since its last frame; the frame puts Δt after the site.

/// The largest frame, its length byte included.
pub const MAX_FRAME: usize = 256;
/// The most text one text frame carries.
pub const TEXT_CHUNK: usize = 200;
/// The most message one Rust-log or panic frame carries.
pub const MESSAGE_MAX: usize = 200;

/// Writes @p v as LEB128 into @p out at @p at; the offset after it, or None when it does not fit.
pub fn put_leb(out: &mut [u8], mut at: usize, mut v: u64) -> Option<usize> {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        *out.get_mut(at)? = if v == 0 { byte } else { byte | 0x80 };
        at += 1;
        if v == 0 {
            return Some(at);
        }
    }
}

/// The LEB128 value at the start of @p bytes, and its length; None when it is cut short or longer than a `u64`'s ten
/// bytes.
pub fn read_leb(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, b) in bytes.iter().enumerate().take(10) {
        v |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// The frame of @p body (`[site LEB128][payload]`) at time delta @p delta, written into @p out; its length, or None
/// when @p body is malformed or the frame would pass MAX_FRAME.
pub fn frame(body: &[u8], delta: u64, out: &mut [u8; MAX_FRAME]) -> Option<usize> {
    let site_len = body.iter().take(10).position(|b| b & 0x80 == 0)? + 1;
    out.get_mut(1..1 + site_len)?
        .copy_from_slice(&body[..site_len]);
    let at = put_leb(out, 1 + site_len, delta)?;
    let rest = &body[site_len..];
    let end = at.checked_add(rest.len()).filter(|&e| e <= MAX_FRAME)?;
    out[at..end].copy_from_slice(rest);
    out[0] = u8::try_from(end - 1).ok()?;
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leb128_value_reads_back_as_written_with_its_length() {
        for v in [0u64, 127, 128, 300, 1 << 40, u64::MAX] {
            let mut out = [0u8; MAX_FRAME];
            let end = put_leb(&mut out, 0, v).unwrap();
            assert_eq!(read_leb(&out[..end]), Some((v, end)));
        }
        assert_eq!(read_leb(&[0xac, 0x02, 9]), Some((300, 2)));
        assert_eq!(read_leb(&[0x80; 11]), None);
        assert_eq!(put_leb(&mut [0u8; 1], 0, 300), None);
    }

    #[test]
    fn a_frame_puts_the_delta_after_the_site() {
        let mut out = [0u8; MAX_FRAME];
        let n = frame(&[0x90, 0x01, 7], 300, &mut out).unwrap();
        assert_eq!(&out[..n], &[5, 0x90, 0x01, 0xac, 0x02, 7]);
    }

    #[test]
    fn a_frame_past_the_cap_is_refused() {
        let mut out = [0u8; MAX_FRAME];
        assert!(frame(&[4; 255], 0, &mut out).is_none());
        assert!(frame(&[0x80; 11], 0, &mut out).is_none());
    }

    #[test]
    fn a_body_that_leaves_no_room_for_its_delta_is_refused() {
        let mut out = [0u8; MAX_FRAME];
        assert!(frame(&[0; MAX_FRAME - 1], 1 << 40, &mut out).is_none());
    }
}
