mod admin;
mod evidence;
pub(crate) mod registry;
#[cfg(test)]
mod regression;
mod scan;
mod shared;
mod status;
mod submit;

pub use admin::{detail as admin_detail, pending as admin_pending, review as admin_review};
pub use scan::capture::capture;
pub use scan::{initialize, scan, verify};
#[cfg(test)]
pub(crate) use scan::browser_inputs::check_browser_inputs;
pub use status::status;
pub use submit::submit;
