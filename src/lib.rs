//! pley302: 302 redirects for a media library kept in 115.
//!
//! The Emby-compatible server keeps answering metadata; this service answers
//! the play requests instead, with a redirect to the 115 edge, and the panel
//! edits the same configuration file the service reads.

pub mod admin;
pub mod cache;
pub mod config;
pub mod emby;
pub mod library;
pub mod logs;
pub mod mapping;
mod media_requests;
pub mod metrics;
mod portal;
mod portal_media;
mod portal_notices;
mod portal_store;
pub mod proxy;
mod rapid115;
pub mod resolver;
mod schema;
mod tmdb;
pub mod v115;
mod watch;
