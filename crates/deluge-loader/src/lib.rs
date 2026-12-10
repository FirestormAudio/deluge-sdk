//! The Deluge app-loader's logic, host-tested.
//!
//! The loader firmware (`firmwares/app-loader`) runs this against the hardware: each module
//! here takes the hardware as a small trait, so the order of what it does — reload the
//! protection, provision, confirm the running slot, lock down before an app — is pinned by tests
//! rather than by reading the firmware. The one exception is `device` (feature `device`): the
//! flash stores' hardware side, which the loader and the probe's slot writer share.

#![cfg_attr(not(test), no_std)]

pub mod boot;
#[cfg(feature = "device")]
pub mod device;
pub mod menu;
pub mod place;
pub mod probe;
pub mod settings;
pub mod splash;
pub mod store;
pub mod uf2;
pub mod update;
