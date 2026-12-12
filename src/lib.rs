//! Yingdu: Emby and Jellyfin media gateway with personal 115 links.
//!
//! The media server keeps answering metadata; this service answers
//! the play requests instead, with a redirect to the 115 edge, and the panel
//! stores its settings in SQLite.

mod account_management;
mod account_store;
pub mod admin;
mod admin_credentials;
mod automation_store;
pub mod cache;
pub mod config;
mod flash;
mod geoip;
pub mod guangya;
pub mod library;
pub mod logs;
pub mod mapping;
mod media_admin;
mod media_automation;
mod media_requests;
pub mod metrics;
mod moviepilot;
mod playback;
mod portal;
mod portal_media;
mod portal_notices;
mod portal_store;
pub mod proxy;
mod rapid115;
pub mod resolver;
mod schema;
mod series_feed;
mod settings_store;
mod tmdb;
pub mod upstream;
pub mod v115;
mod watch;
mod watch_analytics;
