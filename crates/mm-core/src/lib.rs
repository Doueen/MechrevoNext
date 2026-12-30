//! mm-core: minimal hardware-access layer for MECHREVO / Uniwill laptops
//! (replacement for the OEM Control Center stack).

pub mod battery;
pub mod fan_curve;
pub mod kbbl;
pub mod pm2;
pub mod sensors;
pub mod state;
pub mod thermal;
pub mod wmi;

pub use wmi::{OemWmi, WmiReply};
