mod google;
mod login;
mod login_code;
mod logout;
mod password_reset;
mod register;
mod session;
pub mod shared;
mod verify;

pub use google::{callback as google_callback, start as google_start};
pub use login::login;
pub use login_code::{resend as login_code_resend, verify as login_code_verify};
pub use logout::logout;
pub use password_reset::{confirm as password_reset_confirm, request as password_reset_request};
pub use register::register;
pub use session::session_handler;
pub use verify::verify;
