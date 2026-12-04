// SPDX-License-Identifier: GPL-2.0-only

//! Core library for the OpenWrt PON/ONU backup & restore tool.
//!
//! The library is deliberately split into small modules so that the
//! platform-dependent parts (filesystem layout, external commands) are
//! isolated behind [`Platform`]. Unit tests use a mock platform and can run
//! on any host without OpenWrt.

pub mod archive;
pub mod error;
pub mod manifest;
pub mod platform;
pub mod provision;
pub mod snapshot;
pub mod status;
pub mod target;
pub mod uci;
pub mod update;

pub use error::{Error, Result};
pub use target::Target;
