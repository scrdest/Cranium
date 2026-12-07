/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Result codes for Cranium's C entry points.
//! 
//! Every call that hands work to the server and expects an `ApiOutMsg` back returns one of these,
//! because the three failures are not interchangeable to a host: one means "try again in a moment",
//! another means "this server is gone", and the third means the call never made sense.

/// What became of a fire-and-forget call into Cranium.
/// 
/// Deliberately not a `bool`: a host has to tell "the server is not up yet" (retry) apart from "the
/// server has shut down" (do not retry - start another one), and a bare `bool` collapses both into
/// the same answer. The discriminants are stable; a C header exposes them as `CRANIUM_OK` and friends.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiStatus {
    /// Accepted and queued. Any answer arrives later as an `ApiOutMsg`.
    Ok = 0,

    /// No server has been started in this process yet. Retrying after starting one is safe.
    NotStarted = 1,

    /// The server has shut down, or is shutting down. Retrying cannot help: the answer is to start
    /// another server, which this library supports.
    ChannelClosed = 2,

    /// The call could not be represented on the wire - e.g. an Action key that was null or not valid
    /// UTF-8. Nothing was sent.
    InvalidArgument = 3,

    /// The server's input queue is full, i.e. it is not keeping up. Nothing was sent; the message was
    /// dropped rather than blocking the caller's thread, so retrying later is the recovery.
    QueueFull = 4,
}

impl ApiStatus {
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Maps a send attempt onto a status, so that every entry point agrees on what each failure means.
impl From<Result<(), SendFailure>> for ApiStatus {
    fn from(result: Result<(), SendFailure>) -> Self {
        match result {
            Ok(()) => Self::Ok,
            Err(SendFailure::Full) => Self::QueueFull,
            Err(SendFailure::Disconnected) => Self::ChannelClosed,
        }
    }
}

/// The two ways an accepted-for-delivery message can fail to be delivered.
/// 
/// This exists so that `cranium-ffi` can describe the outcome without depending on `crossbeam-channel`
/// - the channel lives in `cranium-api`, which converts its own error type into this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    /// The queue is full.
    Full,
    /// The receiving end is gone.
    Disconnected,
}
