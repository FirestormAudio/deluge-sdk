//! The DIN ports as a connection.

use deluge_midi::connection::{DinSender, Link, Receiver, Sender};
use deluge_midi::{DinDecoder, DinEncoder};

use crate::uart;

/// The DIN ports: bytes from the UART's receive ring with their arrival ticks, bytes into its 16-byte transmit FIFO.
/// No ring of its own: a [`DinSender`]'s queue is the buffer, drained as the FIFO frees. Its identity is `Some(0)`
/// once [`uart::init_midi`] or [`uart::init_midi_stamped`] has run, else `None`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DinLink;

/// The DIN connection's two halves. Make them once: the sender is the port's only encoder.
pub fn din() -> (Receiver<DinLink>, DinSender<DinLink>) {
    (Receiver::new(DinLink), Sender::new(DinLink))
}

impl Link for DinLink {
    type Frame = u8;
    type Decoder = DinDecoder;
    type Encoder = DinEncoder;

    fn identity(&self) -> Option<u32> {
        uart::midi_ready().then_some(0)
    }

    fn decoder(&self) -> DinDecoder {
        DinDecoder::new()
    }

    fn encoder(&self) -> DinEncoder {
        DinEncoder::new()
    }

    fn try_recv(&mut self) -> Option<(u8, u32)> {
        // The low 32 bits of the tick: the stamps are wrapping.
        uart::try_read_midi_stamped().map(|(byte, tick)| (byte, tick as u32))
    }

    fn free(&self) -> usize {
        uart::midi_write_space()
    }

    fn send(&mut self, frame: u8) -> bool {
        uart::try_write_midi(&[frame]) == 1
    }

    async fn wait_recv(&mut self) {
        uart::wait_midi_readable().await;
    }

    async fn wait_free(&mut self) {
        uart::wait_midi_writable().await;
    }
}

#[cfg(test)]
mod tests {
    use deluge_midi::connection::{Link, STAMP_NOW, SendError};

    use super::*;

    #[test]
    fn din_link_has_no_identity_before_init() {
        assert_eq!(DinLink.identity(), None);
        let (mut rx, mut tx) = din();
        assert_eq!(rx.try_recv(), None);
        let note = deluge_midi::message_to_ump(0x90, 60, 100, 0).unwrap();
        assert_eq!(
            tx.try_send_at(STAMP_NOW, &[note]),
            Err(SendError::NoConnection)
        );
        assert_eq!(tx.room(), 0);
    }
}
