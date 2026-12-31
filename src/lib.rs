#![deny(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro,
    clippy::print_stdout,
    clippy::print_stderr
)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod admin_fs;
pub mod api;
pub mod app;
pub mod auth;
pub mod authz;
pub mod branding;
pub mod browser_rtc;
pub mod capabilities;
pub mod cmdrunner;
pub mod color;
pub mod config;
pub mod db;
pub mod editor;
pub mod error;
pub mod events;
pub mod federation;
pub mod files;
pub mod fsops;
pub mod gate;
pub mod hash;
pub mod imageops;
pub mod indexer;
pub mod jobs;
#[cfg(not(windows))]
pub mod jpeg_large;
pub mod jpeg_probe;
pub mod media;
pub mod pathresolver;
pub mod platform;
pub mod policy;
pub mod preferences;
pub mod presence;
pub mod properties;
pub mod raw;
pub mod rotate;
pub mod search;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod service;
#[cfg(target_os = "linux")]
pub mod service_linux;
#[cfg(windows)]
pub mod setup;
#[cfg(target_os = "linux")]
pub mod setup_linux;
pub mod shares;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod shell_thumb;
pub mod state;
pub mod stun;
pub mod terminal_ws;
pub mod thumbs;
pub mod tiff_stream;
pub mod tiles;
pub mod uninstall;
pub mod unzip;
pub mod updates;
pub mod usage;
pub mod web;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod wic;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod winindex;
