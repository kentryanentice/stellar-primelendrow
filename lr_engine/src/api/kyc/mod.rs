mod admin;
mod evidence;
pub(crate) mod registry;
#[cfg(test)]
pub(crate) mod regression;
mod scan;
mod shared;
mod status;
mod submit;
pub(crate) mod testnet;

pub use admin::{detail as admin_detail, pending as admin_pending, review as admin_review};
#[cfg(test)]
pub(crate) use scan::browser_inputs::check_browser_inputs;
pub use scan::capture::capture;
pub use scan::{initialize, scan, verify};
pub use status::status;
pub use submit::submit;
