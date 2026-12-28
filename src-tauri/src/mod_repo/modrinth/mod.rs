//! Modrinth: the site's API, its `.mrpack` format, and installing from either.
//!
//! Split three ways because those are three jobs. `api` speaks HTTP and knows
//! nothing about instances; `mrpack` reads an archive and touches no network;
//! `install` is the only part that writes to the instance.

mod api;
mod install;
mod mrpack;

pub use api::{download_file_by_sha1, list_project_files, project_description, search_projects};
pub use install::Modrinth;
