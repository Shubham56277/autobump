// Shared library — exposes modules for both the web server binary and the CLI binary
pub mod auth;
pub mod bump_manager;
pub mod commands;
pub mod config;
pub mod discord;
pub mod humanizer;
pub mod presence;
pub mod response_detector;
pub mod server_config;
pub mod settings;
pub mod state_store;
pub mod token_extractor;
pub mod webhook;
