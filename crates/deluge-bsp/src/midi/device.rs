//! The USB-MIDI device function as a connection.

use deluge_midi::connection::{
    Link, Receiver, Sender, UsbFrame, UsbFrameDecoder, UsbFrameEncoder, UsbMode, UsbSender,
};
use usb_classes::midi_state::MidiState;

/// The USB-MIDI device function whose state is `state`: event packets on its MIDI 1.0 alternate, UMP on its MIDI 2.0
/// one, one link for every cable (cables are UMP groups).
///
/// Its identity is the host's session and the alternate's epoch together, so a host switching alternates mid-session
/// (and back) resets both halves' codecs: nothing encoded as packets goes out as UMP, or the reverse. `None` while no host session is
/// current.
#[derive(Clone, Copy)]
pub struct DeviceLink {
    state: &'static MidiState,
}

impl DeviceLink {
    pub const fn new(state: &'static MidiState) -> Self {
        Self { state }
    }

    fn mode(&self) -> UsbMode {
        if self.state.midi2_active() {
            UsbMode::Ump
        } else {
            UsbMode::Packets
        }
    }
}

/// The device function's connection: its two halves. Make them once per function: the sender is its only encoder.
pub fn device(state: &'static MidiState) -> (Receiver<DeviceLink>, UsbSender<DeviceLink>) {
    let link = DeviceLink::new(state);
    (Receiver::new(link), Sender::new(link))
}

impl Link for DeviceLink {
    type Frame = UsbFrame;
    type Decoder = UsbFrameDecoder;
    type Encoder = UsbFrameEncoder;

    fn identity(&self) -> Option<u32> {
        let session = self.state.session()?;
        // The alternate epoch changes at every switch, there and back included.
        Some(session.get().wrapping_shl(16) ^ self.state.alternate_epoch())
    }

    fn decoder(&self) -> UsbFrameDecoder {
        UsbFrameDecoder::new(self.mode())
    }

    fn encoder(&self) -> UsbFrameEncoder {
        UsbFrameEncoder::new(self.mode())
    }

    fn try_recv(&mut self) -> Option<(UsbFrame, u32)> {
        match self.mode() {
            UsbMode::Ump => self
                .state
                .try_recv_ump_from_host()
                .map(|(words, tick)| (UsbFrame::Ump(words), tick)),
            UsbMode::Packets => self
                .state
                .packets()
                .try_recv_stamped_packet_from_host()
                .map(|(packet, tick)| (UsbFrame::Packet(packet), tick)),
        }
    }

    fn free(&self) -> usize {
        match self.mode() {
            UsbMode::Ump => self.state.tx_ump_free(),
            UsbMode::Packets => self.state.packets().tx_packet_free(),
        }
    }

    /// Refuses a frame of the other alternate's format: nothing encoded as packets goes out as UMP, or the reverse.
    fn send(&mut self, frame: UsbFrame) -> bool {
        match (frame, self.mode()) {
            (UsbFrame::Packet(packet), UsbMode::Packets) => {
                self.state.packets().try_send_packet_to_host(packet)
            }
            (UsbFrame::Ump(words), UsbMode::Ump) => self.state.try_send_ump_to_host(words),
            _ => false,
        }
    }

    async fn wait_recv(&mut self) {
        self.state.wait_rx().await;
    }

    async fn wait_free(&mut self) {
        self.state.wait_tx_free().await;
    }
}

#[cfg(test)]
mod tests {
    use deluge_midi::connection::{Next, When};
    use deluge_midi::{Sysex7Status, message_to_ump, sysex7};
    use usb_classes::midi_packets::PacketQueues;

    use super::*;

    struct Now;

    impl When for Now {
        fn until(&self, _: u32) -> u64 {
            0
        }
        fn late(&self, _: u32) -> bool {
            false
        }
    }

    fn drain(tx: &mut UsbSender<DeviceLink>) {
        while !matches!(tx.pump(&Now), Next::Idle) {}
    }

    #[test]
    fn device_link_resets_on_an_alternate_switch() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.on_configured(true);
        let (_rx, mut tx) = device(&S);
        let note = message_to_ump(0x90, 0x3C, 0x40, 0).unwrap();
        tx.try_send(&[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
            .unwrap();
        tx.try_send(&[note]).unwrap(); // held behind the SysEx
        S.on_alternate(1);
        tx.try_send(&[note]).unwrap();
        drain(&mut tx);
        assert_eq!(
            P.tx_packet_pending(),
            0,
            "nothing encoded as packets went out"
        );
        assert_eq!(S.try_recv_ump_from_host(), None);
        let mut ump = [0u32; 4];
        let mut sent = 0;
        while let Some(words) = S.try_take_ump_to_host() {
            ump = words;
            sent += 1;
        }
        assert_eq!(
            (sent, ump),
            (1, [0x2090_3C40, 0, 0, 0]),
            "the note alone, as one UMP"
        );
        S.on_alternate(0);
        tx.try_send(&[note]).unwrap();
        drain(&mut tx);
        assert_eq!(P.tx_packet_pending(), 1);
        assert_eq!(S.tx_ump_free(), 16);
    }

    #[test]
    fn device_link_receiver_waits_without_a_session() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.on_configured(true);
        let (mut rx, _tx) = device(&S);
        S.on_enabled(false);
        // A packet the OUT task delivered as the session ended.
        embassy_futures::block_on(P.deliver_packet_from_host([0x09, 0x90, 0x3C, 0x40], 0));
        let mut recv = core::pin::pin!(rx.recv());
        assert!(embassy_futures::poll_once(recv.as_mut()).is_pending());
    }

    #[test]
    fn device_link_identity_changes_on_a_switch_there_and_back() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.on_configured(true);
        let link = DeviceLink::new(&S);
        let before = link.identity();
        S.on_alternate(1);
        S.on_alternate(0);
        assert_ne!(link.identity(), before);
    }

    #[test]
    fn device_link_refuses_a_frame_of_the_other_alternate() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.on_configured(true);
        let mut link = DeviceLink::new(&S);
        assert!(!link.send(UsbFrame::Ump([0x2090_3C40, 0, 0, 0])));
        assert_eq!(S.try_take_ump_to_host(), None);
        assert!(link.send(UsbFrame::Packet([0x09, 0x90, 0x3C, 0x40])));
    }

    #[test]
    fn device_link_has_no_identity_without_a_session() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        assert_eq!(DeviceLink::new(&S).identity(), None);
        S.on_configured(true);
        assert!(DeviceLink::new(&S).identity().is_some());
        S.on_enabled(false);
        assert_eq!(DeviceLink::new(&S).identity(), None);
    }

    #[test]
    fn device_link_receives_stamped_packets_as_ump() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.on_configured(true);
        embassy_futures::block_on(P.deliver_packet_from_host([0x19, 0x90, 0x3C, 0x40], 77));
        let (mut rx, _tx) = device(&S);
        let got = rx.try_recv().expect("the note");
        assert_eq!(
            (got.stamp, got.ump.words),
            (77, [0x2190_3C40, 0, 0, 0]),
            "cable 1 is group 1"
        );
    }
}
