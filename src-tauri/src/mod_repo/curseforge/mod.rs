//! CurseForge: the site's API, the manifest its modpack zips carry, and
//! installing from either.
//!
//! Split the same three ways as `modrinth`, by what each part touches: `api`
//! speaks HTTP, `manifest` reads an archive, `install` writes to the instance.

mod api;
mod install;
mod manifest;

pub use api::{
    list_mod_builds, list_project_files, project_description, project_file_page_url, search_projects,
};
pub(super) use api::resolve_project_files;
pub use install::CurseForge;
