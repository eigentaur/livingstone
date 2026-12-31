//! Query tabs outlive their window: what is open is kept in `open-queries.toml` and
//! opened again with the connection. One list for the whole app, so two windows on
//! the same connection don't overwrite each other's.

use std::collections::HashMap;

use db::{ConnectionId, OpenQueries, OpenQuery, SavedQueryId, SavedQueryStore};
use gpui_kit::*;

#[derive(Default)]
struct State {
    /// `None` until first read. `Some(Err)`: unreadable, so left alone.
    file: Option<db::Result<OpenQueries>>,
    /// Which window's workspace has each query open now.
    owners: HashMap<SavedQueryId, EntityId>,
}
impl Global for State {}

/// This connection's queries that no window has open, now `owner`'s. An unreadable
/// file is an error once, and is never written over.
pub fn take(store: &SavedQueryStore, connection: ConnectionId, owner: EntityId, cx: &mut App) -> db::Result<Vec<OpenQuery>> {
    let state = cx.default_global::<State>();
    let first = state.file.is_none();
    let file = state.file.get_or_insert_with(|| store.load_open());
    match file {
        Ok(f) => {
            let mine: Vec<OpenQuery> = f.queries.iter().filter(|q| q.connection == connection && !state.owners.contains_key(&q.id)).cloned().collect();
            state.owners.extend(mine.iter().map(|q| (q.id, owner)));
            Ok(mine)
        }
        Err(e) if first => Err(e.clone()),
        Err(_) => Ok(Vec::new()),
    }
}

/// `owner`'s open queries are now exactly `queries`. Written only when that changed.
pub fn keep(store: &SavedQueryStore, owner: EntityId, queries: Vec<OpenQuery>, cx: &mut App) -> db::Result<()> {
    let state = cx.default_global::<State>();
    let Some(Ok(file)) = &mut state.file else { return Ok(()) };
    let before = file.clone();
    file.queries.retain(|q| state.owners.get(&q.id) != Some(&owner));
    state.owners.retain(|_, o| *o != owner);
    state.owners.extend(queries.iter().map(|q| (q.id, owner)));
    file.queries.extend(queries);
    if *file == before { Ok(()) } else { store.save_open(file) }
}

/// The window is gone: its queries wait for the connection's next one.
pub fn release(owner: EntityId, cx: &mut App) {
    cx.default_global::<State>().owners.retain(|_, o| *o != owner);
}
