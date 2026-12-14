//! A scripted link for the connection tests: identity, received frames, free room and a log of what was sent, shared
//! by every clone (the receiver's and the sender's).
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec::Vec;

use deluge_midi::connection::{
    Decode, Encode, Link, UsbFrame, UsbFrameDecoder, UsbFrameEncoder, UsbMode,
};
use deluge_midi::{DinDecoder, DinEncoder, UsbDecoder, UsbEncoder};

/// What a test link carries, and the codecs for it.
pub trait Wire: 'static {
    type Frame: Copy + core::fmt::Debug + PartialEq;
    type Decoder: Decode<Self::Frame>;
    type Encoder: Encode<Self::Frame>;
    fn decoder(mode: UsbMode) -> Self::Decoder;
    fn encoder(mode: UsbMode) -> Self::Encoder;
}

/// DIN bytes.
pub struct Din;
/// USB-MIDI 1.0 event packets.
pub struct Usb;
/// The USB device function's frames, packets or UMP by the link's mode.
pub struct Frames;

impl Wire for Din {
    type Frame = u8;
    type Decoder = DinDecoder;
    type Encoder = DinEncoder;
    fn decoder(_: UsbMode) -> DinDecoder {
        DinDecoder::new()
    }
    fn encoder(_: UsbMode) -> DinEncoder {
        DinEncoder::new()
    }
}

impl Wire for Usb {
    type Frame = [u8; 4];
    type Decoder = UsbDecoder;
    type Encoder = UsbEncoder;
    fn decoder(_: UsbMode) -> UsbDecoder {
        UsbDecoder::new()
    }
    fn encoder(_: UsbMode) -> UsbEncoder {
        UsbEncoder::new()
    }
}

impl Wire for Frames {
    type Frame = UsbFrame;
    type Decoder = UsbFrameDecoder;
    type Encoder = UsbFrameEncoder;
    fn decoder(mode: UsbMode) -> UsbFrameDecoder {
        UsbFrameDecoder::new(mode)
    }
    fn encoder(mode: UsbMode) -> UsbFrameEncoder {
        UsbFrameEncoder::new(mode)
    }
}

pub struct State<F> {
    pub identity: Option<u32>,
    pub mode: UsbMode,
    pub rx: VecDeque<(F, u32)>,
    /// Frames the link takes now; each send takes one.
    pub free: usize,
    pub sent: Vec<F>,
    /// How many times `wait_free` was awaited.
    pub free_waits: usize,
    /// Room `wait_free` adds on each wait, after the first.
    pub free_on_wait: usize,
}

pub struct TestLink<W: Wire> {
    pub state: Rc<RefCell<State<W::Frame>>>,
}

impl<W: Wire> Clone for TestLink<W> {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
        }
    }
}

impl<W: Wire> TestLink<W> {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(State {
                identity: Some(1),
                mode: UsbMode::Packets,
                rx: VecDeque::new(),
                free: usize::MAX,
                sent: Vec::new(),
                free_waits: 0,
                free_on_wait: 0,
            })),
        }
    }

    pub fn set_identity(&self, identity: Option<u32>) {
        self.state.borrow_mut().identity = identity;
    }

    pub fn set_mode(&self, mode: UsbMode) {
        self.state.borrow_mut().mode = mode;
    }

    pub fn set_free(&self, free: usize) {
        self.state.borrow_mut().free = free;
    }

    pub fn receive(&self, frame: W::Frame, stamp: u32) {
        self.state.borrow_mut().rx.push_back((frame, stamp));
    }

    pub fn unread(&self) -> usize {
        self.state.borrow().rx.len()
    }

    /// Everything sent so far, emptied.
    pub fn take_sent(&self) -> Vec<W::Frame> {
        core::mem::take(&mut self.state.borrow_mut().sent)
    }
}

impl<W: Wire> Link for TestLink<W> {
    type Frame = W::Frame;
    type Decoder = W::Decoder;
    type Encoder = W::Encoder;

    fn identity(&self) -> Option<u32> {
        self.state.borrow().identity
    }

    fn decoder(&self) -> W::Decoder {
        W::decoder(self.state.borrow().mode)
    }

    fn encoder(&self) -> W::Encoder {
        W::encoder(self.state.borrow().mode)
    }

    fn try_recv(&mut self) -> Option<(W::Frame, u32)> {
        self.state.borrow_mut().rx.pop_front()
    }

    fn free(&self) -> usize {
        self.state.borrow().free
    }

    fn send(&mut self, frame: W::Frame) -> bool {
        let mut s = self.state.borrow_mut();
        if s.free == 0 {
            return false;
        }
        s.free -= 1;
        s.sent.push(frame);
        true
    }

    async fn wait_recv(&mut self) {}

    async fn wait_free(&mut self) {
        let mut s = self.state.borrow_mut();
        s.free_waits += 1;
        if s.free_waits > 1 {
            s.free = s.free.saturating_add(s.free_on_wait);
        }
    }
}
