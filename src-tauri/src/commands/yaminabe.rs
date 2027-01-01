use std::sync::Arc;
use std::time::Duration;

use log::warn;
use tauri::{AppHandle, Emitter, Manager, State};
use yaminabe_launcher_shared::datamodels::{
    InstanceMeta, Platform, ProjectFileTarget, Recipe, RoomStage, RoomView, SearchOptions,
};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::EVT_ROOM;

use crate::{AppState, InstanceActivity};
use crate::commands::instance::{hold_off_sync, instance_meta_file};
use crate::job::Job;
use crate::json::{read_json, write_json};
use crate::mod_repo::search_projects;
use crate::yaminabe::{self, Guest, Room, Sites, Table};

/// How long entering a room waits for CurseForge.
const KEY_TIMEOUT: Duration = Duration::from_secs(10);

impl AppState {
    fn room(&self) -> Result<Arc<Room>, Error> {
        self.room.lock().unwrap().clone().ok_or_else(|| Error::Room("you are in no room.".into()))
    }

    /// Fails while another room is being opened or joined.
    fn start_entering(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, Error> {
        self.entering_room.try_lock().map_err(|_| Error::Room("a room is being opened or joined already.".into()))
    }

    async fn guest(&self, name: String, mods: u32) -> Guest {
        Guest { name, mods, curseforge: self.can_use_curseforge().await }
    }

    /// Whether this launcher has an API key that CurseForge does not refuse. A wrong one
    /// would let the drawing or this player's install fail. Without an answer it counts.
    async fn can_use_curseforge(&self) -> bool {
        let api_key = self.curseforge_api_key();
        if api_key.is_empty() {
            return false;
        }
        let option = SearchOptions { target: ProjectFileTarget::Mod, platform: Platform::CurseForge, ..Default::default() };
        let asked = tokio::time::timeout(KEY_TIMEOUT, search_projects(&option, &self.http_client, &api_key)).await;
        match asked {
            Ok(Ok(_)) => true,
            Ok(Err(e)) => {
                warn!("the CurseForge API key could not be tested: {e}");
                e.is_inconclusive()
            }
            Err(_) => {
                warn!("CurseForge did not answer in time");
                true
            }
        }
    }
}

/// Take a seat in `room`, and leave the one before. The page hears of each change, and
/// what is served gets installed.
fn enter(app: AppHandle, state: &AppState, room: Room) -> RoomView {
    let room = Arc::new(room);
    let view = room.view(&room.table());
    let mut changes = room.watch();
    // Not the room itself, which could then never be left.
    let seat = Arc::downgrade(&room);
    *state.room.lock().unwrap() = Some(room);
    // Also for a page that was opened again meanwhile, which does not get the answer.
    if let Err(e) = app.emit(EVT_ROOM, &view) {
        warn!("failed to emit {EVT_ROOM}: {e}");
    }
    tauri::async_runtime::spawn(async move {
        while changes.changed().await.is_ok() {
            let table = changes.borrow_and_update().clone();
            let Some(room) = seat.upgrade() else { return };
            let view = room.view(&table);
            if let Err(e) = app.emit(EVT_ROOM, &view) {
                warn!("failed to emit {EVT_ROOM}: {e}");
            }
            if table.stage == RoomStage::Served {
                tauri::async_runtime::spawn(install(app, view.instance_id, table));
                return;
            }
        }
    });
    view
}

/// The activity dock shows how it goes and ends. Does nothing while it is under way.
async fn install(app: AppHandle, id: String, table: Table) {
    let Ok(busy) = app.state::<AppState>().claim_unchecked(&id, InstanceActivity::Upgrading) else { return };
    let name = table.recipe.name.clone();
    let job = Job { app: &app, id: &id, name: &name, category: "Yaminabe" };
    let installed = yaminabe::install(job, table, &app.state::<AppState>()).await;
    drop(busy);
    job.end(&installed);
}

/// Open a room on this computer for others to join.
#[tauri::command]
pub async fn open_room(
    app: AppHandle,
    name: String,
    mods: u32,
    recipe: Recipe,
    state: State<'_, AppState>,
) -> Result<RoomView, Error> {
    let _entering = state.start_entering()?;
    let room = Room::open(state.guest(name, mods).await, recipe).await?;
    Ok(enter(app, &state, room))
}

#[tauri::command]
pub async fn join_room(
    app: AppHandle,
    invite: String,
    name: String,
    mods: u32,
    state: State<'_, AppState>,
) -> Result<RoomView, Error> {
    let _entering = state.start_entering()?;
    let room = Room::join(&invite, state.guest(name, mods).await).await?;
    Ok(enter(app, &state, room))
}

/// The room this launcher is in, for a page that was opened again.
#[tauri::command]
pub fn get_room(state: State<'_, AppState>) -> Option<RoomView> {
    state.room().ok().map(|room| room.view(&room.table()))
}

/// Install what the room has served again, after it failed.
#[tauri::command]
pub fn retry_room(app: AppHandle, state: State<'_, AppState>) -> Result<(), Error> {
    let room = state.room()?;
    let table = room.table();
    let id = room.view(&table).instance_id;
    if table.stage != RoomStage::Served || state.instance_dir(&id).is_ok() {
        return Err(Error::Room("there is nothing to install again.".into()));
    }
    tauri::async_runtime::spawn(install(app, id, table));
    Ok(())
}

/// The host leaving closes the room.
#[tauri::command]
pub fn leave_room(state: State<'_, AppState>) {
    state.room.lock().unwrap().take();
}

#[tauri::command]
pub fn set_room_mods(mods: u32, state: State<'_, AppState>) -> Result<(), Error> {
    state.room()?.set_mods(mods);
    Ok(())
}

#[tauri::command]
pub fn set_room_recipe(recipe: Recipe, state: State<'_, AppState>) -> Result<(), Error> {
    state.room()?.set_recipe(recipe)
}

/// Draw the mods of `recipe` for all players, and serve them. CurseForge counts only if
/// every player's launcher can download from it.
#[tauri::command]
pub async fn start_room(recipe: Recipe, state: State<'_, AppState>) -> Result<(), Error> {
    let room = state.room()?;
    // Again, as the page's last change may not have come yet.
    room.set_recipe(recipe)?;
    let table = room.start()?;
    // Weak while it draws, so that leaving closes the room at once.
    let seat = Arc::downgrade(&room);
    drop(room);
    let mut from = vec![Platform::Modrinth];
    if table.players.iter().all(|player| player.curseforge) {
        from.push(Platform::CurseForge);
    }
    let api_key = state.curseforge_api_key();
    let sites = Sites { recipe: &table.recipe, client: &state.http_client, api_key: &api_key };
    let count = table.players.iter().map(|player| player.mods).sum();
    let report = |done| {
        if let Some(room) = seat.upgrade() {
            room.report(done);
        }
    };
    let drawn = yaminabe::draw(&sites, &table.recipe, &from, count, report).await;
    let Some(room) = seat.upgrade() else { return Ok(()) };
    match drawn {
        Ok(pot) => {
            room.end(Some(pot));
            Ok(())
        }
        Err(e) => {
            room.end(None);
            Err(e)
        }
    }
}

/// Show the mod in `file_name` of an instance from a yaminabe from now on, or all without it.
#[tauri::command(async)]
pub fn reveal_mods(id: String, file_name: Option<String>, state: State<'_, AppState>) -> Result<(), Error> {
    let _no_sync = hold_off_sync(&state, &id)?;
    let file = instance_meta_file(&state.instance_dir(&id)?);
    let mut meta: InstanceMeta = read_json(&file)?;
    meta.hidden_mods.retain(|hidden| file_name.as_ref().is_some_and(|shown| shown != hidden));
    write_json(&file, &meta)
}
