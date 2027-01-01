//! Sends chosen programs through chosen adapters, with what Windows itself offers.
//! Nothing is injected into programs, and no driver is added.

pub mod core;
pub mod enforce;
pub mod link;
pub mod marks;
pub mod metric;
pub mod probe;
pub mod programs;
pub mod rules;
pub mod setup;
pub mod traffic;
pub mod wfp;

/// For Windows calls that take text.
pub(crate) fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}
