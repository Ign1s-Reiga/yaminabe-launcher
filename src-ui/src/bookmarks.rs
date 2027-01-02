use std::collections::VecDeque;

use leptos::prelude::*;
use phosphor_leptos::WARNING;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{ModProjectInfo, ProjectId};

use crate::components::ui::Toasts;
use crate::ipc;

#[derive(Serialize)]
struct AddBookmarkArgs {
    project: ModProjectInfo,
}

#[derive(Serialize)]
struct RemoveBookmarkArgs {
    id: ProjectId,
}

/// The bookmarked modpacks, newest first, as the backend last saved them. Loaded
/// once for the whole app, so that every page shows the same ones.
#[derive(Clone, Copy)]
pub struct Bookmarks {
    /// `None` until the backend has answered.
    list: RwSignal<Option<Vec<ModProjectInfo>>>,
    /// The packs whose button was pressed, oldest first. The first is being saved.
    presses: StoredValue<VecDeque<ModProjectInfo>>,
    toasts: Option<Toasts>,
}

impl Bookmarks {
    /// Load them from the backend and provide them to the pages.
    pub fn provide() {
        let bookmarks = Bookmarks {
            list: RwSignal::new(None),
            presses: StoredValue::new(VecDeque::new()),
            toasts: use_context::<Toasts>(),
        };
        provide_context(bookmarks);
        leptos::task::spawn_local(async move {
            match ipc::call_noargs::<Vec<ModProjectInfo>>("get_bookmarks").await {
                // A save that answered first has the newer list.
                Ok(list) => bookmarks.list.update(|known| { known.get_or_insert(list); }),
                Err(e) => log::error!("get_bookmarks failed: {e}"),
            }
        });
    }

    pub fn is_loaded(self) -> bool {
        self.list.with(Option::is_some)
    }

    pub fn list(self) -> Vec<ModProjectInfo> {
        self.list.get().unwrap_or_default()
    }

    pub fn len(self) -> usize {
        self.list.with(|list| list.as_ref().map_or(0, Vec::len))
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn contains(self, id: &ProjectId) -> bool {
        self.list.with(|list| list.iter().flatten().any(|project| project.id == *id))
    }

    /// Bookmark `project`, or drop it if it already is. The list follows what
    /// the backend saved, so a save that fails changes nothing and says so.
    pub fn toggle(self, project: ModProjectInfo) {
        let idle = self.presses.with_value(VecDeque::is_empty);
        self.presses.update_value(|presses| presses.push_back(project));
        if idle {
            leptos::task::spawn_local(self.save_presses());
        }
    }

    /// Save one press after the other, so that each sees what the one before it did.
    async fn save_presses(self) {
        while let Some(project) = self.presses.with_value(|presses| presses.front().cloned()) {
            let id = project.id.clone();
            let saved: Result<Vec<ModProjectInfo>, String> = if untrack(|| self.contains(&id)) {
                ipc::call("remove_bookmark", RemoveBookmarkArgs { id: project.id }).await
            } else {
                ipc::call("add_bookmark", AddBookmarkArgs { project }).await
            };
            match saved {
                Ok(list) => {
                    self.list.set(Some(list));
                    self.presses.update_value(|presses| { presses.pop_front(); });
                }
                Err(e) => {
                    // Later presses of it were to undo what has not happened.
                    self.presses.update_value(|presses| presses.retain(|p| p.id != id));
                    log::error!("saving a bookmark failed: {e}");
                    if let Some(toasts) = self.toasts {
                        toasts.push(WARNING, "Could not save the bookmark".to_string(), vec![e]);
                    }
                }
            }
        }
    }
}
