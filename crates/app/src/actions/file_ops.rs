//! The context menu's other file actions: archives, copy path, new tab, duplicate,
//! terminal, reveal in the system, selection and refresh.

use super::*;

pub fn open_context_menu(s: &mut State, p: usize, at: rune::PointerPress) {
    s.menu = Some((p, at));
    s.menu_sub = None;
    s.pane_new_menu = None;
    s.pane_sort_menu = None;
    s.menu_extract_disabled_reason = None;

    if let Ok(Some((loc, sel))) = selected_single_group(s, p)
        && sel.len() == 1
        && !sel[0].is_dir
        && matches!(&loc, Location::Local(dir) if !crate::network::is_server(dir))
        && crate::archive::is_archive(&sel[0].name)
        && !crate::archive::should_use_builtin_zstd(&s.settings, std::path::Path::new(&sel[0].name))
    {
        let detected = crate::archive::detect_extractors();
        if let Err(err) = crate::archive::check_extract_available(&s.settings, &detected) {
            s.menu_extract_disabled_reason = Some(err.to_message());
        }
    }
}

pub fn close_context_menu(s: &mut State) {
    s.menu = None;
    s.menu_sub = None;
    s.menu_extract_disabled_reason = None;
}

pub fn extract_folder_name(entry: &Entry) -> String {
    crate::archive::folder_stem(&entry.name)
}

pub fn archive_zip_name(loc: &Location, items: &[Entry]) -> String {
    if items.len() == 1 {
        let name = &items[0].name;
        if items[0].is_dir {
            return format!("{name}.zip");
        }
        let stem = std::path::Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(name.as_str());
        return format!("{stem}.zip");
    }
    let parent = match loc {
        Location::Local(dir) => dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("archive")
            .to_string(),
        _ => "archive".into(),
    };
    format!("{parent}.zip")
}

pub fn can_extract_selected(loc: &Location, sel: &[Entry]) -> bool {
    matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        && sel.len() == 1
        && !sel[0].is_dir
        && editable(loc)
        && !in_any_trash(loc)
        && crate::archive::is_archive(&sel[0].name)
}

pub fn why_not_extract(loc: &Location, sel: &[Entry]) -> Option<String> {
    if !matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        || !editable(loc)
        || in_any_trash(loc)
    {
        return Some(if in_any_trash(loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(loc, t!("archive.cant_extract_from_here"))
        });
    }
    if sel.len() != 1 || sel[0].is_dir {
        return Some(t!("archive.select_one_archive").into());
    }
    if !crate::archive::is_archive(&sel[0].name) {
        return Some(t!("archive.not_an_archive").into());
    }
    None
}

pub fn can_compress_selected(loc: &Location, sel: &[Entry]) -> bool {
    matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        && !sel.is_empty()
        && editable(loc)
        && !in_any_trash(loc)
}

pub fn extract_here(s: &mut State, p: usize) {
    extract_selected(s, p, false);
}

pub fn extract_to_folder(s: &mut State, p: usize) {
    extract_selected(s, p, true);
}

pub(crate) fn free_exact_name(
    name: &str,
    is_dir: bool,
    case_insensitive: bool,
    taken: &std::collections::HashSet<String>,
) -> String {
    let clash = |cand: &str| {
        if case_insensitive {
            taken.contains(&cand.to_lowercase())
        } else {
            taken.contains(cand)
        }
    };
    if !clash(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    };
    (2..)
        .map(|k| format!("{stem} ({k}){ext}"))
        .find(|cand| !clash(cand))
        .expect("some number is free")
}

pub(super) fn extract_selected(s: &mut State, p: usize, to_folder: bool) {
    let (loc, sel) = match selected_single_group(s, p) {
        Ok(Some(group)) => group,
        Ok(None) => (s.panes[p].loc.clone(), Vec::new()),
        Err(()) => {
            s.status = t!("actions.multi_folder_not_supported").into();
            return;
        }
    };
    if let Some(why) = why_not_extract(&loc, &sel) {
        s.status = why;
        return;
    }
    let Location::Local(dir) = &loc else {
        s.status = t!("archive.cant_extract_from_here").into();
        return;
    };
    let item = sel.into_iter().next().unwrap();
    let shown_name = shown(&item.name);
    let archive_path = dir.join(&item.name);
    let dir_clone = dir.clone();
    let loc_clone = loc.clone();
    let settings = s.settings.clone();

    s.status = tr!("archive.extracting_name", name = &shown_name);
    let watch_guard = s.local_watch.suppress_dir(dir_clone.clone());
    crate::background(s, move |emit| {
        let _watch_guard = watch_guard;
        let res = (|| -> Result<String, String> {
            let mut builtin_fallback_err = None;
            if crate::archive::should_use_builtin_zstd(&settings, &archive_path) {
                match crate::archive::extract_builtin_zstd_gui(&archive_path, &dir_clone, to_folder)? {
                    None => return Ok(tr!("archive.extracted_name", name = &shown_name)),
                    Some(msg) => builtin_fallback_err = Some(msg),
                }
            }
            let detected = crate::archive::detect_extractors();
            let cmd = crate::archive::build_gui_extract_command(
                &settings,
                &detected,
                &archive_path,
                &dir_clone,
                to_folder,
            )
            .map_err(|e| builtin_fallback_err.clone().unwrap_or_else(|| e.to_message()))?;
            if cmd.needs_preflight() {
                crate::archive::preflight_extract(
                    &cmd,
                    &archive_path,
                    &cmd.dest_dir,
                    !to_folder,
                )?;
            }
            crate::archive::run_tool_command(&cmd)?;
            Ok(tr!("archive.extracted_name", name = &shown_name))
        })();
        emit(crate::Msg::Done {
            reload: vec![loc_clone],
            result: res,
        });
    });
}

pub fn compress_to_zip(s: &mut State, p: usize) {
    let (loc, sel) = match selected_single_group(s, p) {
        Ok(Some(group)) => group,
        Ok(None) => {
            s.status = t!("archive.select_items_to_compress").into();
            return;
        }
        Err(()) => {
            s.status = t!("actions.multi_folder_not_supported").into();
            return;
        }
    };
    if !can_compress_selected(&loc, &sel) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("archive.cant_compress_here"))
        };
        return;
    }
    let Location::Local(dir) = &loc else {
        s.status = t!("archive.cant_compress_here").into();
        return;
    };
    let zip_name = archive_zip_name(&loc, &sel);
    let dest_zip = crate::ops::unique_in(dir, &zip_name);
    let final_shown_zip = dest_zip
        .file_name()
        .and_then(|n| n.to_str())
        .map(shown)
        .unwrap_or_else(|| shown(&zip_name));
    let sources: Vec<PathBuf> = sel.iter().map(|e| dir.join(&e.name)).collect();
    let loc_clone = loc.clone();

    s.status = tr!("archive.compressing_name", name = &final_shown_zip);
    let watch_guard = s.local_watch.suppress_dir(dir.clone());
    crate::background(s, move |emit| {
        let _watch_guard = watch_guard;
        let res = crate::archive::compress_to_zip_local(&sources, &dest_zip)
            .map(|_| tr!("archive.compressed_name", name = &final_shown_zip));
        emit(crate::Msg::Done {
            reload: vec![loc_clone],
            result: res,
        });
    });
}

// -----------------------------------------------------------------------------
// R3: Copy path, open in new tab, duplicate, terminal, reveal, selection, refresh

pub fn copy_path(s: &mut State, p: usize, tx: &mut Tx) {
    let groups = selected_groups(s, p);
    let paths: Vec<String> = if groups.is_empty() {
        let loc = &s.panes[p].loc;
        if matches!(loc, Location::Computer) {
            Vec::new()
        } else {
            let t = crate::address::text(loc);
            if t.is_empty() {
                Vec::new()
            } else {
                vec![t]
            }
        }
    } else {
        groups
            .iter()
            .flat_map(|(loc, items)| items.iter().filter_map(|e| crate::address::item_path_text(loc, e)))
            .collect()
    };
    if paths.is_empty() {
        s.status = t!("actions.nothing_to_copy_path").into();
        return;
    }
    let count = paths.len();
    let joined = paths.join("\n");
    let said = tn!("actions.copied_paths", count);
    copy_and_say(s, tx, joined, said);
}

pub fn open_in_new_tab(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    let target_loc = match groups.as_slice() {
        [(loc, items)] if items.len() == 1 && items[0].is_dir => crate::folder_in(loc, &items[0]),
        _ => s.panes[p].loc.clone(),
    };
    crate::tabs::open_new_tab(s, p, target_loc);
}

pub(super) fn next_copy_name(
    name: &str,
    is_dir: bool,
    case_insensitive: bool,
    taken: &std::collections::HashSet<String>,
) -> String {
    let base = tr!("actions.copy_of_name", name = name);
    free_exact_name(&base, is_dir, case_insensitive, taken)
}

pub(super) fn copy_local_path_to(
    src: &std::path::Path,
    dest: &std::path::Path,
    prog: &crate::ops::Progress,
) -> Result<(), String> {
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    let meta = std::fs::symlink_metadata(src)
        .map_err(|e| tr!("common.couldnt_read_local_error", local = src.display(), error = e))?;
    if meta.file_type().is_symlink() {
        return Err(tr!("archive.symlink_refused", path = src.display()));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dest)
            .map_err(|e| tr!("common.couldnt_create_dir_error", dir = dest.display(), error = e))?;
        let rd = std::fs::read_dir(src).map_err(|e| {
            tr!("common.couldnt_read_local_error", local = src.display(), error = e)
        })?;
        for res in rd {
            let de = res.map_err(|e| {
                tr!("common.couldnt_read_local_error", local = src.display(), error = e)
            })?;
            copy_local_path_to(&de.path(), &dest.join(de.file_name()), prog)?;
        }
    } else {
        let copied = std::fs::copy(src, dest)
            .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        prog.bytes
            .fetch_add(copied, std::sync::atomic::Ordering::Relaxed);
        if prog.cancelled() {
            let _ = std::fs::remove_file(dest);
            return Err(crate::ops::CANCELLED.into());
        }
    }
    Ok(())
}

pub(super) fn duplicate_drive_folder_recursive(
    drive: &openexplorer_gdrive::Drive,
    src_id: &str,
    dest_parent_id: &str,
    dest_name: &str,
    shared_drive: Option<&str>,
    prog: &crate::ops::Progress,
) -> Result<(), String> {
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    let new_folder = drive
        .create_folder(dest_name, dest_parent_id)
        .map_err(|e| e.to_string())?;
    let mut children = Vec::new();
    drive
        .list(src_id, shared_drive, |page, _more| {
            children.extend(page);
            !prog.cancelled()
        })
        .map_err(|e| e.to_string())?;
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    for child in &children {
        if prog.cancelled() {
            return Err(crate::ops::CANCELLED.into());
        }
        if child.is_dir && child.target.is_none() {
            duplicate_drive_folder_recursive(
                drive,
                &child.id,
                &new_folder.id,
                &child.name,
                shared_drive,
                prog,
            )?;
        } else {
            drive
                .copy(child, &new_folder.id, &child.name)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Makes `batch`'s copies one by one with `each`, then says how many were made and reloads `loc`.
fn run_duplicates(batch: &crate::transfers::Batch, emit: &dyn Fn(crate::Msg), loc: Location, mut each: impl FnMut(usize, &crate::ops::Progress) -> Result<(), String>) {
    let mut done = 0;
    let result = batch.run(|i, prog| {
        each(i, prog)?;
        done += 1;
        Ok(())
    });
    emit(crate::Msg::Done { reload: vec![loc], result: result.map(|_| tn!("actions.duplicated_items", done)) });
}

pub fn duplicate(s: &mut State, p: usize) {
    let (loc, sel) = match selected_single_group(s, p) {
        Ok(Some(group)) => group,
        Ok(None) => return,
        Err(()) => {
            s.status = t!("actions.multi_folder_not_supported").into();
            return;
        }
    };
    if !editable(&loc) || in_any_trash(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.cant_duplicate_here"))
        };
        return;
    }
    match &loc {
        Location::Local(dir) => {
            let rows: Vec<(crate::transfers::End, crate::transfers::End)> = sel
                .iter()
                .map(|e| {
                    let src = dir.join(&e.name);
                    (
                        crate::transfers::End::local(&src),
                        crate::transfers::End::local(dir),
                    )
                })
                .collect();
            let batch = crate::transfers::queue(
                &mut s.transfers,
                s.waker.clone(),
                crate::transfers::Op::Copy,
                rows,
            );
            let dir_clone = dir.clone();
            let loc_clone = loc.clone();
            let items: Vec<(String, bool)> =
                sel.into_iter().map(|e| (e.name, e.is_dir)).collect();
            let ticket = s.transfer_lanes.local.register();
            let watch_guard = s.local_watch.suppress_dir(dir_clone.clone());
            crate::background(s, move |emit| {
                let _watch_guard = watch_guard;
                let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
                    emit(crate::Msg::Done { reload: vec![loc_clone], result: batch.summary() });
                    return;
                };
                let mut taken = std::collections::HashSet::new();
                if let Ok(rd) = std::fs::read_dir(&dir_clone) {
                    for de in rd.flatten() {
                        let name = de.file_name().to_string_lossy().into_owned();
                        taken.insert(if crate::ops::IGNORES_CASE {
                            name.to_lowercase()
                        } else {
                            name
                        });
                    }
                }
                run_duplicates(&batch, emit, loc_clone, |i, prog| {
                    let (name, is_dir) = &items[i];
                    let copy_name = next_copy_name(name, *is_dir, crate::ops::IGNORES_CASE, &taken);
                    taken.insert(if crate::ops::IGNORES_CASE {
                        copy_name.to_lowercase()
                    } else {
                        copy_name.clone()
                    });
                    let src = dir_clone.join(name);
                    let dest = dir_clone.join(&copy_name);
                    if let Err(e) = copy_local_path_to(&src, &dest, prog) {
                        if *is_dir {
                            let _ = std::fs::remove_dir_all(&dest);
                        } else {
                            let _ = std::fs::remove_file(&dest);
                        }
                        return Err(e);
                    }
                    Ok(())
                });
            });
        }
        Location::Drive { email, .. } => {
            if !s.accounts.iter().any(|a| a.email == *email) {
                s.status = tr!("actions.bookmark_account_missing", account = email);
                return;
            }
            let Some((_, parent_id)) = drive_folder(&loc) else {
                s.status = t!("actions.cant_duplicate_here").into();
                return;
            };
            let shared_drive = drive_shared_id(&loc);
            let rows: Vec<(crate::transfers::End, crate::transfers::End)> = sel
                .iter()
                .map(|e| {
                    (
                        crate::transfers::End::drive_item(&loc, e),
                        crate::transfers::End::drive(&loc, None),
                    )
                })
                .collect();
            let batch = crate::transfers::queue(
                &mut s.transfers,
                s.waker.clone(),
                crate::transfers::Op::Copy,
                rows,
            );
            let aref = crate::AccountRef::of(s, email);
            let loc_clone = loc.clone();
            // The items as listed, each a folder of its own: a shortcut to a folder is duplicated as
            // the folder it lists, as before.
            let items: Vec<DriveFile> = sel.iter().map(|e| DriveFile { target: None, drive_id: None, owned_by_me: Some(true), ..drive_file(e) }).collect();
            let ticket = s.transfer_lanes.drive.register();
            crate::background(s, move |emit| {
                let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
                    emit(crate::Msg::Done { reload: vec![loc_clone], result: batch.summary() });
                    return;
                };
                let listed = aref.open(emit).and_then(|drive| {
                    let mut taken = std::collections::HashSet::new();
                    drive
                        .list(&parent_id, shared_drive.as_deref(), |page, _more| {
                            for f in page {
                                taken.insert(shown(&f.name));
                            }
                            true
                        })
                        .map_err(|e| e.to_string())?;
                    Ok((drive, taken))
                });
                let (drive, mut taken) = match listed {
                    Ok(listed) => listed,
                    Err(e) => {
                        batch.abandon(&e);
                        emit(crate::Msg::Done { reload: vec![loc_clone], result: Err(e) });
                        return;
                    }
                };
                run_duplicates(&batch, emit, loc_clone, |i, prog| {
                    let df = &items[i];
                    let copy_name = next_copy_name(&shown(&df.name), df.is_dir, false, &taken);
                    taken.insert(copy_name.clone());
                    let typed_copy = typed(&copy_name);
                    if df.is_dir && df.target.is_none() {
                        duplicate_drive_folder_recursive(
                            &drive,
                            &df.id,
                            &parent_id,
                            &typed_copy,
                            shared_drive.as_deref(),
                            prog,
                        )?;
                    } else {
                        drive
                            .copy(df, &parent_id, &typed_copy)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(())
                });
            });
        }
        Location::Server { .. } => {
            crate::servers::duplicate(s, &loc, sel);
        }
        _ => {
            s.status = t!("actions.cant_duplicate_here").into();
        }
    }
}

pub fn open_in_terminal(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    let target = match groups.as_slice() {
        [(Location::Local(dir), items)]
            if !crate::network::is_server(dir) && items.len() == 1 && items[0].is_dir =>
        {
            dir.join(&items[0].name)
        }
        _ => {
            let Location::Local(dir) = &s.panes[p].loc else {
                s.status = t!("actions.terminal_local_only").into();
                return;
            };
            if crate::network::is_server(dir) {
                s.status = t!("actions.terminal_local_only").into();
                return;
            }
            dir.clone()
        }
    };
    if let Err(e) = crate::ops::open_in_terminal(&target) {
        s.status = e;
    }
}

pub fn reveal_in_os(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    if let Some((loc, items)) = groups.first()
        && let Some(first) = items.first()
    {
        match loc {
            Location::Local(dir) => {
                if crate::network::is_server(dir) {
                    s.status = t!("actions.reveal_local_only").into();
                    return;
                }
                if let Err(e) = crate::ops::reveal_in_os(&dir.join(&first.name)) {
                    s.status = e;
                }
            }
            Location::Found(_) => {
                let target = PathBuf::from(&first.id);
                if crate::network::is_server(&target) {
                    s.status = t!("actions.reveal_local_only").into();
                    return;
                }
                if let Err(e) = crate::ops::reveal_in_os(&target) {
                    s.status = e;
                }
            }
            _ => s.status = t!("actions.reveal_local_only").into(),
        }
        return;
    }
    match &s.panes[p].loc {
        Location::Local(dir) => {
            if crate::network::is_server(dir) {
                s.status = t!("actions.reveal_local_only").into();
                return;
            }
            if let Err(e) = crate::ops::open_folder_in_os(dir) {
                s.status = e;
            }
        }
        _ => {
            s.status = t!("actions.reveal_local_only").into();
        }
    }
}

pub fn select_all(s: &mut State, p: usize) {
    if s.panes[p].is_miller_split() {
        crate::miller::select_all_active(s, p);
        return;
    }
    let expandable = s.settings.expandable_folders;
    let pane = &mut s.panes[p];
    pane.selected.clear();
    if pane.shown_mode() == crate::model::ViewMode::Details
        && expandable
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
    {
        pane.expand.clear_hidden_selection();
        for row in &pane.expand.rows {
            if let crate::expand::VisibleRow::Item { key, .. } = row {
                pane.selected.insert(key.clone());
            }
        }
        return;
    }
    for entry in &pane.entries {
        pane.selected.insert(entry.id.clone());
    }
}

pub fn invert_selection(s: &mut State, p: usize) {
    if s.panes[p].is_miller_split() {
        let pane = &mut s.panes[p];
        if let Some(col) = pane.miller.cols.get_mut(pane.miller.active_col) {
            let prev = std::mem::take(&mut col.selected);
            for entry in &col.entries {
                if !prev.contains(&entry.id) {
                    col.selected.insert(entry.id.clone());
                }
            }
            col.version += 1;
        }
        crate::miller::sync_to_pane(&mut s.panes[p]);
        return;
    }
    let expandable = s.settings.expandable_folders;
    let pane = &mut s.panes[p];
    let prev = std::mem::take(&mut pane.selected);
    if pane.shown_mode() == crate::model::ViewMode::Details
        && expandable
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
    {
        pane.expand.clear_hidden_selection();
        for row in &pane.expand.rows {
            if let crate::expand::VisibleRow::Item { key, .. } = row
                && !prev.contains(key)
            {
                pane.selected.insert(key.clone());
            }
        }
        return;
    }
    for entry in &pane.entries {
        if !prev.contains(&entry.id) {
            pane.selected.insert(entry.id.clone());
        }
    }
}

pub fn refresh(s: &mut State, p: usize) {
    crate::pane::refresh_manual(s, p);
}

/// Whether Rune provides a native OS share sheet on the current platform.
///
/// Matches `rune-shell` (`e6e2dfd5`): macOS implements `NSSharingServicePicker`, while Windows
/// and Linux return `ShareError::Unsupported`.
pub fn native_share_supported() -> bool {
    cfg!(target_os = "macos")
}

/// Validates that `loc` is a local location and every resolved path is non-UNC, returning those
/// paths for the OS share sheet.
pub fn local_share_paths(loc: &Location, selected: &[Entry]) -> Option<Vec<PathBuf>> {
    let paths = crate::open_with::validate_local_files(loc, selected).ok()?;
    paths.iter().all(|p| crate::network::unc(p).is_none()).then_some(paths)
}

/// Whether the context menu should offer the native OS "Share…" action for `groups`.
pub fn can_native_share_groups(
    groups: &[(Location, Vec<Entry>)],
    picker: bool,
    supported: bool,
) -> bool {
    supported
        && !picker
        && !groups.is_empty()
        && groups.iter().all(|(l, items)| local_share_paths(l, items).is_some())
}

/// Builds a [`rune::Share`] payload from validated local file paths.
///
/// Leaves `title` unset because `rune-shell`'s macOS `NSSharingServicePicker` turns `title` into
/// an extra standalone `NSString` item alongside the `NSURL` file entries.
pub fn build_native_share(paths: &[PathBuf]) -> Option<rune::Share> {
    if paths.is_empty() {
        return None;
    }
    let mut share = rune::Share::new();
    for path in paths {
        share = share.file(path.clone());
    }
    Some(share)
}

/// Opens the native OS share sheet for the selected local files in pane `p`.
pub fn share_local_files(s: &mut State, p: usize, anchor: rune::PopupAnchor, tx: &mut Tx) {
    let mut paths = Vec::new();
    for (loc, items) in selected_groups(s, p) {
        let Some(group_paths) = local_share_paths(&loc, &items) else {
            return;
        };
        paths.extend(group_paths);
    }
    let Some(share) = build_native_share(&paths) else { return };
    tx.share(share, anchor, |s: &mut State, result, _| match result {
        Ok(_) | Err(rune::ShareError::Empty | rune::ShareError::Busy) => {}
        Err(rune::ShareError::Unsupported(_)) => {
            crate::fail(s, t!("actions.share_unsupported").into());
        }
        Err(rune::ShareError::Failed(why)) => {
            crate::fail(s, tr!("actions.share_failed", error = why));
        }
    });
}

#[cfg(test)]
mod share_tests {
    use super::*;

    fn file(name: &str) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size: Some(12),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn dir(name: &str) -> Entry {
        Entry { is_dir: true, ..file(name) }
    }

    #[test]
    fn native_share_action_visibility_is_strictly_local_files_when_supported() {
        let local = Location::Local(crate::test_path("Users/Ana/Docs"));
        let found = Location::Found(Box::new(crate::model::Found {
            text: "report".into(),
            within: Some(crate::test_path("Users/Ana")),
            place: "Ana".into(),
        }));
        let drive = Location::drive("ana@example.com", Space::MyDrive);
        let mock = Location::Mock(vec![]);
        let server = Location::Server {
            server: Box::new(openexplorer_remote::Server {
                id: "s1".into(),
                name: "SFTP".into(),
                protocol: openexplorer_remote::Protocol::Sftp,
                brand: None,
                host: "example.com".into(),
                port: 22,
                user: "u".into(),
                root: "/".into(),
                key: None,
                host_key: None,
                cert: None,
                connections: 1,
                implicit: false,
                base_id: String::new(),
                base_path: Vec::new(),
                base: None,
            }),
            path: vec![],
            find: None,
        };

        let one = [file("report.pdf")];
        let two = [file("a.png"), file("b.txt")];
        let found_item = [Entry {
            id: crate::test_path("Users/Ana/report.pdf").to_string_lossy().into_owned(),
            ..file("report.pdf")
        }];

        let show = |loc: &Location, items: &[Entry], picker: bool, supported: bool| {
            can_native_share_groups(&[(loc.clone(), items.to_vec())], picker, supported)
        };

        assert!(show(&local, &one, false, true));
        assert!(show(&local, &two, false, true));
        assert!(show(&found, &found_item, false, true));

        // Hidden when unsupported, in picker window, or with empty groups.
        assert!(!show(&local, &one, false, false));
        assert!(!show(&local, &one, true, true));
        assert!(!can_native_share_groups(&[], false, true));

        // Hidden for folders, mixed selections, and empty selection.
        assert!(!show(&local, &[], false, true));
        assert!(!show(&local, &[dir("Sub")], false, true));
        assert!(!show(&local, &[file("a.txt"), dir("Sub")], false, true));

        // Hidden for cloud, remote server, and mock locations.
        assert!(!show(&drive, &one, false, true));
        assert!(!show(&server, &one, false, true));
        assert!(!show(&mock, &one, false, true));

        // Hidden for UNC network shares in both Local and Found results.
        #[cfg(windows)]
        {
            let unc = Location::Local(PathBuf::from(r"\\server\share"));
            assert!(!show(&unc, &one, false, true));
            let found_unc = [Entry {
                id: r"\\server\share\report.pdf".into(),
                ..file("report.pdf")
            }];
            assert!(!show(&found, &found_unc, false, true));
        }
    }

    #[test]
    fn build_native_share_populates_files_without_extra_title() {
        assert!(build_native_share(&[]).is_none());

        let single = crate::test_path("tmp/photo.png");
        let share = build_native_share(std::slice::from_ref(&single)).expect("single share");
        assert_eq!(share.files, vec![single]);
        assert_eq!(share.title, None);

        let multi = vec![crate::test_path("tmp/a.png"), crate::test_path("tmp/b.pdf")];
        let share = build_native_share(&multi).expect("multi share");
        assert_eq!(share.files, multi);
        assert_eq!(share.title, None);
    }
}
