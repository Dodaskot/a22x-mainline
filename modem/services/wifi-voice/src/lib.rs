// SPDX-License-Identifier: GPL-2.0-or-later
//! The sound of a call over Wi-Fi. The modem has no part in such a call, so
//! somebody has to encode the microphone and to decode the other side.
//!
//! This is not done in the modem service, which is root: what a stranger
//! sends ends in a codec library here, with the rights of the user only. The
//! service keeps the tunnel and its keys, and passes two datagram sockets,
//! for the media and for its reports.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod call;
pub mod codec;
pub mod headset;
pub mod library;
pub mod link;
pub mod ring;
pub mod route;
pub mod service;
pub mod sound;
