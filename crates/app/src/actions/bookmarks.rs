//! Pinned folders and recent files.

use super::*;

pub fn bookmark_of_location(loc: &Location) -> Option<crate::tree_bookmarks::BookmarkLocation> {
    if in_any_trash(loc) {
        return None;
    }
    match loc {
        Location::Local(path) => {
            if path.as_os_str().is_empty() || crate::network::is_server(path) {
                return None;
            }
            Some(crate::tree_bookmarks::BookmarkLocation::Local {
                path: path.clone(),
            })
        }
        Location::Drive { email, space, path } => {
            let pinned_space = match space {
                Space::MyDrive => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
                Space::Shared { id, name } => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                Space::SharedWithMe if !path.is_empty() => {
                    crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe
                }
                Space::SharedWithMe
                | Space::Starred
                | Space::SharedDrives
                | Space::Recent
                | Space::Trash
                | Space::Search(_) => return None,
            };
            let item_id = match (path.last(), space) {
                (Some((id, _)), _) => id.clone(),
                (None, Space::Shared { id, .. }) => id.clone(),
                (None, _) => String::new(),
            };
            let path_names = path.iter().map(|(_, n)| shown(n)).collect();
            Some(crate::tree_bookmarks::BookmarkLocation::Drive {
                email: email.clone(),
                space: pinned_space,
                item_id,
                path_names,
            })
        }
        Location::Server { server, path, find: None } => {
            Some(crate::tree_bookmarks::BookmarkLocation::Server {
                server_id: server.id.clone(),
                path: path.clone(),
                server_label: server.name.clone(),
            })
        }
        Location::Mock(path) => Some(crate::tree_bookmarks::BookmarkLocation::Mock {
            path: path.clone(),
        }),
        _ => None,
    }
}

pub fn bookmark_label(loc: &Location) -> String {
    match loc {
        Location::Local(path) => path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| path.display().to_string()),
        Location::Drive { space, path, .. } => path
            .last()
            .map(|(_, n)| shown(n))
            .unwrap_or_else(|| match space {
                Space::MyDrive => t!("common.my_drive").into(),
                Space::Shared { name, .. } => name.clone(),
                Space::SharedDrives => t!("model.shared_drives").into(),
                Space::SharedWithMe => t!("common.shared_with_me").into(),
                Space::Recent => t!("tree.recent").into(),
                Space::Starred => t!("common.starred").into(),
                Space::Trash => t!("common.trash").into(),
                Space::Search(_) => t!("common.search").into(),
            }),
        Location::Server { server, path, .. } => {
            path.last().cloned().unwrap_or_else(|| server.name.clone())
        }
        Location::Mock(path) => path.last().cloned().unwrap_or_else(|| "Mock".into()),
        _ => crate::address::text(loc),
    }
}

pub fn can_pin_location(loc: &Location) -> bool {
    bookmark_of_location(loc).is_some()
}

pub fn is_location_pinned(s: &State, loc: &Location) -> bool {
    bookmark_of_location(loc).is_some_and(|b| s.bookmarks.is_pinned(&b))
}

pub(super) fn save_bookmarks_if_persistent(s: &State) {
    #[cfg(not(test))]
    s.bookmarks.save();
    #[cfg(test)]
    let _ = s;
}

pub fn mark_bookmark_missing(s: &mut State, id: &str) {
    if s.missing_bookmarks.insert(id.to_string()) {
        s.tree.version += 1;
    }
}

pub fn clear_bookmark_missing(s: &mut State, id: &str) {
    if s.missing_bookmarks.remove(id) {
        s.tree.version += 1;
    }
}

pub fn pin_folder(s: &mut State, loc: &Location) {
    let Some(target) = bookmark_of_location(loc) else { return };
    let label = bookmark_label(loc);
    match s
        .bookmarks
        .pin(label.clone(), target, crate::tree_bookmarks::now_ms())
    {
        crate::tree_bookmarks::PinOutcome::Pinned(id) => {
            save_bookmarks_if_persistent(s);
            if !s.settings.sidebar.places_order.is_empty() {
                let pin_key = format!("pin:{id}");
                s.settings.sidebar.places_order.retain(|k| k != &pin_key);
                s.settings.sidebar.places_order.insert(0, pin_key);
                s.settings.save();
            }
            s.tree.version += 1;
            crate::jump_list::sync(s);
            s.status = tr!("actions.pinned_name", name = &label);
        }
        crate::tree_bookmarks::PinOutcome::AlreadyPinned => {
            s.status = tr!("actions.already_pinned_name", name = &label);
        }
        crate::tree_bookmarks::PinOutcome::LimitReached => {
            s.status = tr!(
                "actions.pin_limit_reached",
                max = crate::tree_bookmarks::MAX_PINNED
            );
        }
    }
}

pub fn unpin_folder(s: &mut State, id: &str) {
    let label = s
        .bookmarks
        .pinned_by_id(id)
        .map(|p| p.label.clone())
        .unwrap_or_default();
    if s.bookmarks.unpin(id) {
        s.missing_bookmarks.remove(id);
        save_bookmarks_if_persistent(s);
        let pin_key = format!("pin:{id}");
        if s.settings.sidebar.places_order.iter().any(|k| k == &pin_key) {
            s.settings.sidebar.places_order.retain(|k| k != &pin_key);
            s.settings.save();
        }
        s.tree.version += 1;
        crate::jump_list::sync(s);
        s.status = tr!("actions.unpinned_name", name = &label);
    }
}

pub fn unpin_location(s: &mut State, loc: &Location) {
    let Some(target) = bookmark_of_location(loc) else { return };
    let existing_id = s.bookmarks.find_pinned(&target).map(|p| p.id.clone());
    if let Some(id) = existing_id {
        unpin_folder(s, &id);
    }
}

pub fn record_recent_entry(s: &mut State, loc: &Location, entry: &Entry) {
    if entry.is_dir || in_any_trash(loc) {
        return;
    }
    let label = shown(&entry.name);
    let target = match loc {
        Location::Local(dir) => crate::tree_bookmarks::BookmarkLocation::Local {
            path: dir.join(&entry.name),
        },
        Location::Found(_) => crate::tree_bookmarks::BookmarkLocation::Local {
            path: PathBuf::from(&entry.id),
        },
        Location::Drive { email, space, path } => {
            let pinned_space = match space {
                Space::Shared { id, name } => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                Space::SharedWithMe => crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe,
                Space::Trash => return,
                _ => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
            };
            let mut path_names: Vec<String> = path.iter().map(|(_, n)| shown(n)).collect();
            path_names.push(label.clone());
            crate::tree_bookmarks::BookmarkLocation::Drive {
                email: email.clone(),
                space: pinned_space,
                item_id: entry.id.clone(),
                path_names,
            }
        }
        Location::DriveSearch(_) => {
            let Some(origin) = &entry.drive_origin else { return };
            let pinned_space = match &origin.shared_drive {
                Some((id, name)) => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                None => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
            };
            crate::tree_bookmarks::BookmarkLocation::Drive {
                email: origin.email.clone(),
                space: pinned_space,
                item_id: entry.id.clone(),
                path_names: vec![label.clone()],
            }
        }
        Location::Server { server, .. } => {
            let segs = crate::servers::segs_of(loc, entry);
            crate::tree_bookmarks::BookmarkLocation::Server {
                server_id: server.id.clone(),
                path: segs,
                server_label: server.name.clone(),
            }
        }
        _ => return,
    };
    let id = s.bookmarks.record_recent(
        label,
        target,
        entry.mime.clone(),
        entry.size,
        crate::tree_bookmarks::now_ms(),
    );
    s.missing_bookmarks.remove(&id);
    save_bookmarks_if_persistent(s);
    s.tree.version += 1;
}

pub fn remove_recent_file(s: &mut State, id: &str) {
    let label = s
        .bookmarks
        .recent_by_id(id)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    if s.bookmarks.remove_recent(id) {
        s.missing_bookmarks.remove(id);
        save_bookmarks_if_persistent(s);
        s.tree.version += 1;
        s.status = tr!("actions.removed_from_recent", name = &label);
    }
}

pub fn clear_recent_files(s: &mut State) {
    let recent_ids: Vec<String> = s.bookmarks.recent.iter().map(|r| r.id.clone()).collect();
    if s.bookmarks.clear_recent() {
        for id in recent_ids {
            s.missing_bookmarks.remove(&id);
        }
        save_bookmarks_if_persistent(s);
        s.tree.version += 1;
        s.status = t!("actions.recent_cleared").into();
    }
}

pub(super) fn drive_space_from_pinned(space: &crate::tree_bookmarks::PinnedDriveSpace) -> Space {
    match space {
        crate::tree_bookmarks::PinnedDriveSpace::MyDrive => Space::MyDrive,
        crate::tree_bookmarks::PinnedDriveSpace::Shared { drive_id, drive_name } => Space::Shared {
            id: drive_id.clone(),
            name: drive_name.clone(),
        },
        crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe => Space::SharedWithMe,
    }
}

fn fail_bookmark(s: &mut State, id: &str, status: String) {
    mark_bookmark_missing(s, id);
    s.status = status;
}

fn require_bookmark_account(s: &mut State, id: &str, email: &str) -> bool {
    if s.accounts.iter().any(|a| a.email == email) {
        return true;
    }
    fail_bookmark(s, id, tr!("actions.bookmark_account_missing", account = email));
    false
}

fn require_bookmark_server(s: &mut State, id: &str, server_id: &str, server_label: &str) -> Option<openexplorer_remote::Server> {
    if let Some(sv) = s.servers.list.iter().find(|sv| sv.id == server_id).cloned() {
        return Some(sv);
    }
    fail_bookmark(s, id, tr!("actions.bookmark_server_missing", server = server_label));
    None
}

fn emit_pinned_result(emit: &dyn Fn(crate::Msg), id: String, pane: usize, moves: u64, result: Result<crate::address::Reached, String>) {
    match result {
        Ok(reached) => {
            emit(crate::Msg::BookmarkOk { id });
            emit(crate::Msg::Reached { pane, moves, result: Ok(reached) });
        }
        Err(message) => emit(crate::Msg::BookmarkMissing { id, message }),
    }
}

pub fn open_pinned(s: &mut State, p: usize, id: &str, _tx: &mut Tx) {
    let Some(entry) = s.bookmarks.pinned_by_id(id).cloned() else { return };
    match entry.target {
        crate::tree_bookmarks::BookmarkLocation::Local { path } => {
            if !path.is_dir() {
                fail_bookmark(s, id, tr!("actions.pinned_target_missing", name = &entry.label));
                return;
            }
            clear_bookmark_missing(s, id);
            crate::navigate(s, p, Location::Local(path));
        }
        crate::tree_bookmarks::BookmarkLocation::Drive {
            email,
            space,
            item_id,
            ..
        } => {
            if !require_bookmark_account(s, id, &email) {
                return;
            }
            let target_space = drive_space_from_pinned(&space);
            let is_space_root = item_id.is_empty()
                || matches!(
                    &space,
                    crate::tree_bookmarks::PinnedDriveSpace::Shared { drive_id: sd_id, .. } if sd_id == &item_id
                );
            if is_space_root {
                clear_bookmark_missing(s, id);
                crate::navigate(s, p, Location::drive(&email, target_space));
                return;
            }
            let aref = crate::AccountRef::of(s, &email);
            let label = entry.label.clone();
            let moves = s.panes[p].moves;
            let id_owned = id.to_string();
            crate::background(s, move |emit| {
                let result = (|| -> Result<crate::address::Reached, String> {
                    let drive = aref.open(emit)?;
                    let st = drive.status(&item_id).map_err(|e| e.to_string())?;
                    if st.trashed {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    }
                    let place = drive.place(&item_id).map_err(|e| e.to_string())?;
                    let mut path = place.folders;
                    path.push((item_id.clone(), place.name));
                    let loc_space = match place.top {
                        openexplorer_gdrive::Top::MyDrive => Space::MyDrive,
                        openexplorer_gdrive::Top::SharedDrive { id: sid, name: sname } => {
                            Space::Shared { id: sid, name: sname }
                        }
                        openexplorer_gdrive::Top::SharedWithMe => Space::SharedWithMe,
                    };
                    Ok(crate::address::Reached {
                        loc: Location::Drive {
                            email,
                            space: loc_space,
                            path,
                        },
                        reveal: None,
                    })
                })();
                emit_pinned_result(emit, id_owned, p, moves, result);
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Server {
            server_id,
            path,
            server_label,
        } => {
            let Some(sv) = require_bookmark_server(s, id, &server_id, &server_label) else {
                return;
            };
            let at_root = path.is_empty();
            let dest = crate::servers::folder(&sv, path);
            if at_root {
                clear_bookmark_missing(s, id);
                crate::navigate(s, p, dest);
                return;
            }
            let Some((_, remote_dir)) = crate::servers::target(&dest) else {
                fail_bookmark(s, id, tr!("actions.pinned_target_missing", name = &entry.label));
                return;
            };
            let pool = s.servers.pool.clone();
            let label = entry.label.clone();
            let moves = s.panes[p].moves;
            let id_owned = id.to_string();
            crate::background(s, move |emit| {
                let result = crate::servers::with(&pool, &sv, |c| {
                    let Some(item) = c.stat(&remote_dir).map_err(|e| e.to_string())? else {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    };
                    if !item.is_dir {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    }
                    Ok(crate::address::Reached { loc: dest, reveal: None })
                });
                emit_pinned_result(emit, id_owned, p, moves, result);
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Mock { path } => {
            clear_bookmark_missing(s, id);
            crate::navigate(s, p, Location::Mock(path));
        }
    }
}

pub fn open_recent(s: &mut State, _p: usize, id: &str, _tx: &mut Tx) {
    let Some(entry) = s.bookmarks.recent_by_id(id).cloned() else { return };
    match entry.target {
        crate::tree_bookmarks::BookmarkLocation::Local { path } => {
            if !path.is_file() {
                fail_bookmark(s, id, tr!("actions.recent_target_missing", name = &entry.name));
                return;
            }
            match crate::ops::open(&path) {
                Ok(()) => {
                    clear_bookmark_missing(s, id);
                    let _ = s.bookmarks.record_recent(
                        entry.name.clone(),
                        crate::tree_bookmarks::BookmarkLocation::Local { path: path.clone() },
                        entry.mime.clone(),
                        entry.size,
                        crate::tree_bookmarks::now_ms(),
                    );
                    save_bookmarks_if_persistent(s);
                    s.tree.version += 1;
                }
                Err(e) => {
                    s.status = e;
                }
            }
        }
        crate::tree_bookmarks::BookmarkLocation::Drive {
            email,
            item_id,
            ..
        } => {
            if !require_bookmark_account(s, id, &email) {
                return;
            }
            let aref = crate::AccountRef::of(s, &email);
            let label = entry.name.clone();
            let mime = entry.mime.clone();
            let size = entry.size;
            let id_owned = id.to_string();
            s.status = tr!("actions.opening_shown", shown = &label);
            crate::background(s, move |emit| {
                let probe = (|| -> Result<PathBuf, String> {
                    let drive = aref.open(emit)?;
                    let st = drive.status(&item_id).map_err(|e| e.to_string())?;
                    if st.trashed {
                        return Err(tr!("actions.recent_target_missing", name = &label));
                    }
                    if mime
                        .as_deref()
                        .is_some_and(|m| m.starts_with("application/vnd.google-apps."))
                    {
                        return Ok(PathBuf::from(format!("https://drive.google.com/open?id={item_id}")));
                    }
                    let dir = std::env::temp_dir().join("openexplorer-open");
                    let _ = std::fs::create_dir_all(&dir);
                    let df = openexplorer_gdrive::DriveFile {
                        id: item_id,
                        name: st.name.clone(),
                        is_dir: false,
                        mime: mime.unwrap_or_default(),
                        size,
                        modified: None,
                        target: None,
                        md5: None,
                        starred: false,
                        drive_id: None,
                        owned_by_me: Some(true),
                    };
                    let raw_name = openexplorer_gdrive::download::local_name(&df);
                    let safe_name = crate::ops::windows_name(&raw_name);
                    let safe_name = if safe_name.is_empty() || safe_name == "." || safe_name == ".." {
                        "file".to_string()
                    } else {
                        safe_name
                    };
                    let local_path = crate::ops::unique_in(&dir, &safe_name);
                    drive
                        .download(&df, &local_path, false, &mut |_| true)
                        .map_err(|e| e.to_string())?;
                    Ok(local_path)
                })();
                match probe {
                    Ok(target) => {
                        emit(crate::Msg::BookmarkOk { id: id_owned });
                        let result = crate::ops::open(&target).map(|()| String::new());
                        emit(crate::Msg::Done { reload: Vec::new(), result });
                    }
                    Err(message) => {
                        emit(crate::Msg::BookmarkMissing { id: id_owned, message });
                    }
                }
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Server {
            server_id,
            mut path,
            server_label,
        } => {
            let Some(sv) = require_bookmark_server(s, id, &server_id, &server_label) else {
                return;
            };
            let Some(name) = path.pop() else {
                fail_bookmark(s, id, tr!("actions.recent_target_missing", name = &entry.name));
                return;
            };
            crate::servers::open_recent_file(s, sv, path, name, id.to_string());
        }
        crate::tree_bookmarks::BookmarkLocation::Mock { .. } => {
            s.status = t!("actions.bookmark_not_available").into();
        }
    }
}

pub fn open_recent_containing_folder(s: &mut State, p: usize, id: &str) {
    let Some(rec) = s.bookmarks.recent_by_id(id).cloned() else { return };
    match rec.target {
        crate::tree_bookmarks::BookmarkLocation::Local { path } => {
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return };
            let name = name.to_string_lossy().into_owned();
            arrive(
                s,
                p,
                crate::address::Reached {
                    loc: Location::Local(dir.to_path_buf()),
                    reveal: Some((name.clone(), name)),
                },
            );
        }
        crate::tree_bookmarks::BookmarkLocation::Drive { email, item_id, .. } => {
            if !s.accounts.iter().any(|a| a.email == email) {
                s.status = tr!("actions.bookmark_account_missing", account = &email);
                return;
            }
            let moves = s.panes[p].moves;
            let label = rec.name;
            let account = email.clone();
            crate::drive_task(
                s,
                &email,
                t!("actions.find_the_folder"),
                move |d| {
                    d.place(&item_id).map(|place| crate::address::Reached {
                        loc: crate::address::place_location(account, place),
                        reveal: Some((item_id, label)),
                    })
                },
                move |result| crate::Msg::Reached { pane: p, moves, result },
            );
        }
        crate::tree_bookmarks::BookmarkLocation::Server { server_id, mut path, server_label } => {
            let Some(sv) = s.servers.list.iter().find(|sv| sv.id == server_id).cloned() else {
                s.status = tr!("actions.bookmark_server_missing", server = &server_label);
                return;
            };
            let name = path.pop().unwrap_or_default();
            arrive(
                s,
                p,
                crate::address::Reached {
                    loc: crate::servers::folder(&sv, path),
                    reveal: if name.is_empty() { None } else { Some((name.clone(), name)) },
                },
            );
        }
        crate::tree_bookmarks::BookmarkLocation::Mock { mut path } => {
            let name = path.pop().unwrap_or_default();
            arrive(
                s,
                p,
                crate::address::Reached {
                    loc: Location::Mock(path),
                    reveal: if name.is_empty() { None } else { Some((name.clone(), name)) },
                },
            );
        }
    }
}
