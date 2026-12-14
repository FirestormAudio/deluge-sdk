//! A hosted device's string descriptors (USB 2.0 §9.6.7), read in the device's first language.

use embassy_usb_driver::host::{SplitInfo, UsbHostAllocator, UsbPipe, pipe};
use embassy_usb_driver::{EndpointInfo, EndpointType};
use embassy_usb_host::control::SetupPacket;

/// The string descriptor type.
const STRING: u8 = 0x03;
/// The language asked for when a device lists none: US English.
const US_ENGLISH: u16 = 0x0409;
/// The longest string descriptor (its length is one byte).
const MAX_DESCRIPTOR: usize = 255;
/// How long one string request may take. A string is a few packets, answered in milliseconds; a
/// device that NAKs it for longer is not going to answer.
const REQUEST_TIMEOUT: embassy_time::Duration = embassy_time::Duration::from_millis(200);

/// The text of string descriptor `desc`, cut at the last whole character that fits in `N` bytes;
/// empty when `desc` is not a string descriptor. A unit that is no character (a lone surrogate)
/// reads as U+FFFD.
pub fn decode_string<const N: usize>(desc: &[u8]) -> heapless::String<N> {
    let mut out = heapless::String::new();
    if desc.len() < 2 || desc[1] != STRING {
        return out;
    }
    let len = usize::from(desc[0]).clamp(2, desc.len());
    let units = desc[2..len]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]));
    for c in char::decode_utf16(units) {
        if out.push(c.unwrap_or(char::REPLACEMENT_CHARACTER)).is_err() {
            break;
        }
    }
    out
}

/// A device's control pipe, for reading its strings.
///
/// Each request is given [`REQUEST_TIMEOUT`]; after one times out the device is asked nothing
/// more and every later string reads empty, so an unresponsive device costs at most two timeouts
/// (its language and one string), never a hang.
pub struct DeviceStrings<'d, A: UsbHostAllocator<'d>> {
    pipe: A::Pipe<pipe::Control, pipe::InOut>,
    language: u16,
    /// A request timed out: the device is asked nothing more.
    unresponsive: bool,
}

impl<'d, A: UsbHostAllocator<'d>> DeviceStrings<'d, A> {
    /// Open the control pipe of the device at `addr` (endpoint 0 packets `max_packet0` bytes) and
    /// learn its first language, US English when it lists none or the request fails. `None` when
    /// no control pipe is free.
    pub async fn open(
        alloc: &A,
        addr: u8,
        max_packet0: u16,
        split: Option<SplitInfo>,
    ) -> Option<Self> {
        let ep0 = EndpointInfo {
            addr: 0.into(),
            ep_type: EndpointType::Control,
            max_packet_size: max_packet0,
            interval_ms: 0,
        };
        let pipe = alloc
            .alloc_pipe::<pipe::Control, pipe::InOut>(addr, &ep0, split)
            .ok()?;
        let mut strings = Self {
            pipe,
            language: US_ENGLISH,
            unresponsive: false,
        };
        let mut buf = [0u8; 4];
        if let Some(desc) = strings.request(0, 0, &mut buf).await
            && desc.len() >= 4
            && desc[1] == STRING
        {
            let first = u16::from_le_bytes([desc[2], desc[3]]);
            if first != 0 {
                strings.language = first;
            }
        }
        Some(strings)
    }

    /// String `index` in the device's language; empty for index 0 (no string), a failed request or
    /// an unresponsive device.
    pub async fn read<const N: usize>(&mut self, index: u8) -> heapless::String<N> {
        if index == 0 {
            return heapless::String::new();
        }
        let mut buf = [0u8; MAX_DESCRIPTOR];
        match self.request(index, self.language, &mut buf).await {
            Some(desc) => decode_string(desc),
            None => heapless::String::new(),
        }
    }

    /// GET_DESCRIPTOR(STRING `index`) in `language`, into `buf`: the bytes received, or `None` (a
    /// failed request, or none made of an unresponsive device). The pipe's `control_in` must be
    /// cancel-safe: one that times out is dropped part-way.
    async fn request<'b>(
        &mut self,
        index: u8,
        language: u16,
        buf: &'b mut [u8],
    ) -> Option<&'b [u8]> {
        if self.unresponsive {
            return None;
        }
        let mut packet = SetupPacket::get_descriptor(false, STRING, index, buf.len() as u16);
        packet.index = language;
        let setup = packet.to_bytes();
        let read = self.pipe.control_in(&setup, buf);
        match embassy_time::with_timeout(REQUEST_TIMEOUT, read).await {
            Ok(Ok(n)) => Some(&buf[..n]),
            Ok(Err(_)) => None,
            Err(_) => {
                self.unresponsive = true;
                None
            }
        }
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use crate::host::mock::{MockAlloc, MockState};

    /// A string descriptor holding `s` as UTF-16LE.
    fn descriptor(s: &str) -> heapless::Vec<u8, 64> {
        let mut v = heapless::Vec::new();
        v.extend_from_slice(&[0, 0x03]).unwrap();
        for unit in s.encode_utf16() {
            v.extend_from_slice(&unit.to_le_bytes()).unwrap();
        }
        v[0] = v.len() as u8;
        v
    }

    #[test]
    fn decodes_utf16() {
        let s: heapless::String<32> = decode_string(&descriptor("SQ-1 Sequencer"));
        assert_eq!(s.as_str(), "SQ-1 Sequencer");
    }

    #[test]
    fn decodes_a_surrogate_pair() {
        let s: heapless::String<32> = decode_string(&descriptor("a\u{1F3B9}"));
        assert_eq!(s.as_str(), "a\u{1F3B9}");
    }

    #[test]
    fn cuts_at_a_char_boundary() {
        // 'é' is 2 bytes and '€' 3: 1 + 2 fit in 4, the '€' does not.
        let s: heapless::String<4> = decode_string(&descriptor("aé€"));
        assert_eq!(s.as_str(), "aé");
    }

    #[test]
    fn not_a_string_descriptor_is_empty() {
        let s: heapless::String<32> = decode_string(&[4, 0x02, b'a', 0]);
        assert_eq!(s.as_str(), "");
    }

    #[test]
    fn a_length_shorter_than_its_header_is_empty() {
        let s: heapless::String<32> = decode_string(&[0, 0x03, b'a', 0]);
        assert_eq!(s.as_str(), "");
    }

    #[test]
    fn reads_in_the_devices_first_language() {
        let state = MockState::leak();
        let mut reads = state.control_reads.borrow_mut();
        reads
            .push(heapless::Vec::from_slice(&[6, 0x03, 0x07, 0x04, 0x09, 0x04]).unwrap())
            .unwrap();
        reads
            .push(heapless::Vec::from_slice(&descriptor("Keystep")).unwrap())
            .unwrap();
        drop(reads);
        let alloc = MockAlloc::new(state);

        let mut strings =
            embassy_futures::block_on(DeviceStrings::open(&alloc, 3, 64, None)).expect("open");
        let s: heapless::String<32> = embassy_futures::block_on(strings.read(2));
        assert_eq!(s.as_str(), "Keystep");
        let setups = state.setups.borrow();
        // GET_DESCRIPTOR(STRING 0), then GET_DESCRIPTOR(STRING 2) in language 0x0407.
        assert_eq!(setups[0][2..6], [0x00, 0x03, 0x00, 0x00]);
        assert_eq!(setups[1][2..6], [0x02, 0x03, 0x07, 0x04]);
    }

    #[test]
    fn index_zero_reads_nothing() {
        let state = MockState::leak();
        state
            .control_reads
            .borrow_mut()
            .push(heapless::Vec::from_slice(&[4, 0x03, 0x09, 0x04]).unwrap())
            .unwrap();
        let alloc = MockAlloc::new(state);

        let mut strings =
            embassy_futures::block_on(DeviceStrings::open(&alloc, 3, 64, None)).expect("open");
        let s: heapless::String<32> = embassy_futures::block_on(strings.read(0));
        assert_eq!(s.as_str(), "");
        assert_eq!(
            state.setups.borrow().len(),
            1,
            "only the language was asked"
        );
    }

    /// Poll `f` to completion, advancing the mock clock 1 ms per pending poll, for at most
    /// `max_ms`; also the milliseconds it took. `None` if it is still pending then.
    fn drive<F: core::future::Future>(f: F, max_ms: u64) -> Option<(F::Output, u64)> {
        let mut f = core::pin::pin!(f);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        for ms in 0..max_ms {
            if let core::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return Some((v, ms));
            }
            embassy_time::MockDriver::get().advance(embassy_time::Duration::from_millis(1));
        }
        None
    }

    #[test]
    fn a_device_that_never_answers_reads_empty_and_is_asked_no_more() {
        let state = MockState::leak();
        state
            .control_reads
            .borrow_mut()
            .push(heapless::Vec::from_slice(&[4, 0x03, 0x09, 0x04]).unwrap())
            .unwrap();
        let alloc = MockAlloc::new(state);
        let mut strings =
            embassy_futures::block_on(DeviceStrings::open(&alloc, 3, 64, None)).expect("open");
        state.control_hangs.set(true);

        let (s, took) = drive(strings.read::<32>(2), 1_000).expect("gives up");
        assert_eq!(s.as_str(), "");
        assert!(took >= 200 && took < 300, "gave up after {took} ms");
        let asked = state.setups.borrow().len();
        let (s, took) = drive(strings.read::<32>(3), 1_000).expect("answers at once");
        assert_eq!((s.as_str(), took), ("", 0));
        assert_eq!(state.setups.borrow().len(), asked, "nothing more was asked");
    }

    #[test]
    fn a_language_reply_that_is_no_string_reads_us_english() {
        for reply in [[4u8, 0x02, 0x07, 0x04], [4, 0x03, 0x00, 0x00]] {
            let state = MockState::leak();
            state
                .control_reads
                .borrow_mut()
                .push(heapless::Vec::from_slice(&reply).unwrap())
                .unwrap();
            let alloc = MockAlloc::new(state);
            let mut strings =
                embassy_futures::block_on(DeviceStrings::open(&alloc, 3, 64, None)).expect("open");
            let _: heapless::String<32> = embassy_futures::block_on(strings.read(1));
            assert_eq!(
                state.setups.borrow()[1][4..6],
                [0x09, 0x04],
                "reply {reply:?}"
            );
        }
    }

    #[test]
    fn a_device_without_languages_reads_us_english() {
        let state = MockState::leak();
        state
            .control_reads
            .borrow_mut()
            .push(heapless::Vec::from_slice(&[2, 0x03]).unwrap())
            .unwrap();
        let alloc = MockAlloc::new(state);

        let mut strings =
            embassy_futures::block_on(DeviceStrings::open(&alloc, 3, 64, None)).expect("open");
        let _: heapless::String<32> = embassy_futures::block_on(strings.read(1));
        assert_eq!(state.setups.borrow()[1][4..6], [0x09, 0x04]);
    }
}
