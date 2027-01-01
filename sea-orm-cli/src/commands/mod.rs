use std::fmt::Display;

use colored::Colorize;

#[cfg(feature = "cli")]
pub mod entity;
#[cfg(feature = "codegen")]
pub mod generate;
#[cfg(feature = "cli")]
pub mod init;
pub mod migrate;
#[cfg(feature = "cli")]
pub mod session;
pub mod subprocess;

#[cfg(feature = "codegen")]
pub use generate::*;
pub use migrate::*;

use std::error::Error;
pub(super) type BoxErr = Box<dyn Error>;

pub fn handle_error<E>(error: E)
where
    E: Display,
{
    eprintln!("{} {error}", "Error:".red().bold());
    ::std::process::exit(1);
}
