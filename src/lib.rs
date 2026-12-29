//! The player as a library: the terminal binary (`main.rs`) and the Android app
//! (`android/jni`, through [`mobile`]) run the same code.

pub mod app;
pub mod config;
pub mod core;
pub mod mobile;
pub mod skin;
pub mod ui;
