// SPDX-License-Identifier: GPL-3.0-only

//! Load sampling for the WMDE stack.
//!
//! [`probe`] turns `/proc` counters into one [`probe::Sample`] per tick and is plain `std`. It
//! reads neither a config nor a locale: the consumer owns both. The graphs that draw the
//! samples are `cosmic::wmde_graph` in libcosmic.

pub mod probe;
