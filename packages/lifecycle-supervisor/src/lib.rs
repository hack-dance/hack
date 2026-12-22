//! The installer and the CLI use the same framed protocol as the resident owner.
pub mod mask;
pub mod protocol;

pub const VERSION: &str = concat!(
    "hack-lifecycle-supervisor ",
    env!("CARGO_PKG_VERSION"),
    " protocol=1 incremental=1"
);
pub const HANDSHAKE: &str = "--internal-lifecycle-supervisor-handshake";

pub type Result<T> = std::result::Result<T, std::io::Error>;

pub fn refused() -> std::io::Error {
    std::io::Error::other("Lifecycle operation refused; values omitted")
}
