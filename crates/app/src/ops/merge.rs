//! Copying or moving into a folder that may already hold the names: conflicts, merging a folder
//! into an existing one, and moving.

use super::*;

/// Result of a conflict-aware local transfer.
#[derive(Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Skipped,
    Copied { made: PathBuf, replaced: bool },
    Moved { from: PathBuf, to: PathBuf, replaced: bool },
    Merged,
}

/// Copies or moves `src` into `dst`, resolving destination collisions with `resolver`.
/// Same-folder copies auto-rename without prompting; folders meeting folders merge.
#[cfg(test)]
pub fn transfer_local(src: &Path, dst: &Path, move_item: bool, prog: &Progress, resolver: Option<&crate::conflict::Resolver>) -> Result<TransferOutcome, String> {
    transfer_local_capped(src, dst, move_item, prog, resolver, None)
}

/// [`transfer_local`], optionally capping folder copy threads with `max_threads`.
pub(crate) fn transfer_local_capped(
    src: &Path,
    dst: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
) -> Result<TransferOutcome, String> {
    use crate::conflict::{self, Decision};
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if !move_item && src.parent().is_some_and(|p| same_path(p, dst)) {
        return copy_into_capped(src, dst, prog, max_threads).map(|made| TransferOutcome::Copied { made, replaced: false });
    }
    if move_item && src.parent().is_some_and(|p| same_path(p, dst)) {
        return Ok(TransferOutcome::Moved { from: src.to_path_buf(), to: src.to_path_buf(), replaced: false });
    }
    if src.is_dir() && path_within(dst, src) {
        return Err(if move_item {
            tr!("common.cant_move_the_folder_name", name)
        } else {
            tr!("common.cant_copy_the_folder_name", name)
        });
    }
    let to = dst.join(&name);
    if !crate::conflict::path_occupied(&to) {
        return if move_item {
            move_into_capped(src, dst, prog, max_threads).map(|to| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
        } else {
            copy_tree_capped(src, &to, prog, max_threads)
                .map(|_| TransferOutcome::Copied { made: to.clone(), replaced: false })
                .map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
        };
    }
    if src.is_dir() && to.is_dir() {
        let mut kept = false;
        merge_local_dir(src, &to, move_item, prog, resolver, max_threads, &mut kept)?;
        if move_item && !kept {
            let _ = std::fs::remove_dir(src);
        }
        return Ok(TransferOutcome::Merged);
    }
    let Some(res) = resolver else {
        return if move_item {
            move_into_capped(src, dst, prog, max_threads).map(|to| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
        } else {
            copy_into_capped(src, dst, prog, max_threads).map(|made| TransferOutcome::Copied { made, replaced: false })
        };
    };
    let src_info = local_file_info(src, &name, src.parent(), None, None);
    let dst_info = local_file_info(&to, &name, Some(dst), None, None);
    let free = conflict::numbered_local(dst, &name, src.is_dir(), &|_| false);
    let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
    let src_ref = (!src.is_dir()).then(|| crate::compare::CompareRef::Local(src.to_path_buf()));
    let dst_ref = (!to.is_dir()).then(|| crate::compare::CompareRef::Local(to.clone()));
    match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
        Decision::Cancel => Err(CANCELLED.into()),
        Decision::Skip => {
            prog.skip();
            Ok(TransferOutcome::Skipped)
        }
        Decision::Replace if !src.is_dir() && !to.is_dir() => transfer_local_file(src, &to, &name, move_item, true, prog).map(|(target, replaced)| {
            if move_item {
                TransferOutcome::Moved { from: src.to_path_buf(), to: target, replaced }
            } else {
                TransferOutcome::Copied { made: target, replaced }
            }
        }),
        Decision::KeepBoth | Decision::Replace => {
            if move_item {
                if std::fs::rename(src, &free).is_ok() {
                    return Ok(TransferOutcome::Moved { from: src.to_path_buf(), to: free, replaced: false });
                }
                copy_tree_capped(src, &free, prog, max_threads).map_err(|e| failed(e, &free, src.is_dir(), &tr!("ops.couldnt_move_name", name)))?;
                let removed = if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
                removed
                    .map(|_| TransferOutcome::Moved { from: src.to_path_buf(), to: free, replaced: false })
                    .map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
            } else {
                copy_tree_capped(src, &free, prog, max_threads)
                    .map(|_| TransferOutcome::Copied { made: free.clone(), replaced: false })
                    .map_err(|e| failed(e, &free, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
            }
        }
    }
}

fn transfer_local_file(src: &Path, to: &Path, name: &str, move_item: bool, overwrite: bool, prog: &Progress) -> Result<(PathBuf, bool), String> {
    if move_item {
        if std::fs::rename(src, to).is_ok() {
            return Ok((to.to_path_buf(), overwrite));
        }
        copy_file_to(src, to, overwrite, prog).map_err(|e| {
            if e.kind() == std::io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                tr!("ops.couldnt_move_name_error", name, error = e)
            }
        })?;
        std::fs::remove_file(src).map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))?;
        Ok((to.to_path_buf(), overwrite))
    } else {
        copy_file_to(src, to, overwrite, prog).map_err(|e| {
            if e.kind() == std::io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                tr!("ops.couldnt_copy_name_error", name, error = e)
            }
        })?;
        Ok((to.to_path_buf(), overwrite))
    }
}

fn merge_local_dir(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
    kept: &mut bool,
) -> Result<(), String> {
    let n = copy_threads_for_folders(move_item, &[src], to, max_threads);
    if n > 1 {
        return merge_local_dir_parallel(src, to, move_item, prog, resolver, n, kept);
    }
    merge_local_dir_in_turn(src, to, move_item, prog, resolver, max_threads, kept)
}

/// Splits `in_turn` (rows not eligible for [`transfer_fresh`]) into existing-folder merges that
/// can share one parallel [`transfer_merged`] pool, and all remaining rows that must still run
/// one at a time in selection order. A row joins `merges` only when its name is unique across all
/// `sources`, it isn't nested with another row in `sources`, it isn't already in `dst` or holding
/// `dst`, and both `src` and `dst.join(name)` are directories.
pub(crate) fn split_merge_rows(sources: &[PathBuf], in_turn: &[usize], dst: &Path) -> (Vec<usize>, Vec<usize>) {
    if in_turn.len() <= 1 {
        return (Vec::new(), in_turn.to_vec());
    }
    let names: Vec<Option<String>> = sources.iter().map(|p| p.file_name().map(|n| path_key(Path::new(n)))).collect();
    let mut count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for name in names.iter().flatten() {
        *count.entry(name).or_default() += 1;
    }
    let same_parent_all = sources.first().is_none_or(|first| sources.iter().all(|s| s.parent() == first.parent()));
    if !same_parent_all {
        // Multi-parent selections (search results) keep existing-folder merges sequential so
        // nested ancestor/descendant rows stay strictly ordered.
        return (Vec::new(), in_turn.to_vec());
    }
    in_turn.iter().copied().partition(|&i| {
        let src = &sources[i];
        let Some(key) = names[i].as_deref() else { return false };
        let Some(name) = src.file_name() else { return false };
        count[key] == 1
            && !src.parent().is_some_and(|p| same_path(p, dst))
            && src.is_dir()
            && !path_within(dst, src)
            && dst.join(name).is_dir()
    })
}

/// Shared plan for merging one existing folder `src` into `to` in parallel.
struct MergeConflict {
    src_dir: PathBuf,
    child_src: PathBuf,
    child_name: String,
    to_dir: PathBuf,
    child_to: PathBuf,
    child_is_dir: bool,
    known_size: Option<u64>,
}

#[derive(Default)]
struct MergePlan {
    files: Vec<FileTask>,
    fresh_dirs: Vec<(PathBuf, PathBuf)>,
    move_files: Vec<PathBuf>,
    merged_dirs: Vec<PathBuf>,
    conflicts: Vec<MergeConflict>,
    total_bytes: u64,
}

fn collect_merge(src_dir: &Path, to_dir: &Path, prog: &Progress, plan: &mut MergePlan) -> Result<(), String> {
    let mut raw = Vec::new();
    let entries = std::fs::read_dir(src_dir).map_err(|e| tr!("ops.couldnt_read_src_error", src = src_dir.display(), error = e))?;
    for entry in entries {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let entry = entry.map_err(|e| tr!("ops.couldnt_read_src_error", src = src_dir.display(), error = e))?;
        raw.push(entry);
    }
    let occupied = dest_names_bounded(to_dir, raw.len());
    for entry in raw {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let child_src = entry.path();
        let os_name = entry.file_name();
        let child_name = os_name.to_string_lossy().into_owned();
        let child_to = to_dir.join(&os_name);
        let ft = entry.file_type().ok();
        let is_symlink = ft.as_ref().is_some_and(|t| t.is_symlink());
        let child_is_dir = match ft {
            Some(t) if !is_symlink => t.is_dir(),
            _ => child_src.is_dir(),
        };
        let is_taken = match &occupied {
            Some(set) => set.contains(&path_key(Path::new(&os_name))),
            None => crate::conflict::path_occupied(&child_to),
        };
        if !is_taken {
            if child_is_dir {
                plan.fresh_dirs.push((child_src, child_to));
            } else {
                let known_size = if is_symlink { None } else { entry.metadata().map(|m| m.len()).ok() };
                plan.total_bytes = plan.total_bytes.saturating_add(known_size.unwrap_or(0));
                plan.move_files.push(child_src.clone());
                plan.files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
            }
            continue;
        }
        if child_is_dir && child_to.is_dir() {
            collect_merge(&child_src, &child_to, prog, plan)?;
            plan.merged_dirs.push(child_src);
            continue;
        }
        let known_size = if child_is_dir || is_symlink { None } else { entry.metadata().map(|m| m.len()).ok() };
        plan.total_bytes = plan.total_bytes.saturating_add(known_size.unwrap_or(0));
        plan.conflicts.push(MergeConflict {
            src_dir: src_dir.to_path_buf(),
            child_src,
            child_name,
            to_dir: to_dir.to_path_buf(),
            child_to,
            child_is_dir,
            known_size,
        });
    }
    Ok(())
}

fn resolve_merge_conflicts(
    plan: &mut MergePlan,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    kept: &mut bool,
    unsize_on_skip: bool,
) -> Result<(), String> {
    use crate::conflict::{self, Choice, Decision};
    let conflicts = std::mem::take(&mut plan.conflicts);
    let mut deferred_keep_both: Vec<(MergeConflict, PathBuf)> = Vec::new();
    let mut reserved: HashSet<String> = HashSet::new();
    for item in conflicts {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let Some(res) = resolver else {
            let free = unique_where(&item.to_dir, &item.child_name, &|p| reserved.contains(&path_key(p)));
            reserved.insert(path_key(&free));
            if item.child_is_dir {
                plan.fresh_dirs.push((item.child_src, free));
            } else {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: free, known_size: item.known_size, overwrite: false });
            }
            continue;
        };
        // Fast path when a batch-wide policy is already active: avoid per-item `FileInfo::local`
        // and `numbered_local` metadata probes on thousands of skipped/replaced files.
        match res.policy() {
            Some(Choice::Skip) => {
                *kept = true;
                let skip_bytes = item.known_size.unwrap_or_else(|| if unsize_on_skip { measure(&item.child_src, &|| prog.cancelled()) } else { 0 });
                plan.total_bytes = plan.total_bytes.saturating_sub(item.known_size.unwrap_or(0));
                if unsize_on_skip {
                    prog.unsize(skip_bytes);
                }
                continue;
            }
            Some(Choice::Replace) if !item.child_is_dir && !item.child_to.is_dir() => {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: item.child_to, known_size: item.known_size, overwrite: true });
                continue;
            }
            _ => {}
        }
        let src_info = local_file_info(&item.child_src, &item.child_name, Some(&item.src_dir), Some(item.child_is_dir), item.known_size);
        let dst_info = local_file_info(&item.child_to, &item.child_name, Some(&item.to_dir), None, None);
        let free = conflict::numbered_local(&item.to_dir, &item.child_name, item.child_is_dir, &|p| reserved.contains(&path_key(p)));
        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| item.child_name.clone());
        let src_ref = (!item.child_is_dir).then(|| crate::compare::CompareRef::Local(item.child_src.clone()));
        let dst_ref = (!item.child_to.is_dir()).then(|| crate::compare::CompareRef::Local(item.child_to.clone()));
        match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
            Decision::Cancel => return Err(CANCELLED.into()),
            Decision::Skip => {
                *kept = true;
                let skip_bytes = item.known_size.unwrap_or_else(|| if unsize_on_skip { measure(&item.child_src, &|| prog.cancelled()) } else { 0 });
                plan.total_bytes = plan.total_bytes.saturating_sub(item.known_size.unwrap_or(0));
                if unsize_on_skip {
                    prog.unsize(skip_bytes);
                }
            }
            Decision::Replace if !item.child_is_dir && !item.child_to.is_dir() => {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: item.child_to, known_size: item.known_size, overwrite: true });
            }
            Decision::KeepBoth | Decision::Replace => {
                reserved.insert(path_key(&free));
                deferred_keep_both.push((item, free));
            }
        }
    }
    for (item, free) in deferred_keep_both {
        if item.child_is_dir {
            plan.fresh_dirs.push((item.child_src, free));
        } else {
            plan.move_files.push(item.child_src.clone());
            plan.files.push(FileTask { src: item.child_src, to: free, known_size: item.known_size, overwrite: false });
        }
    }
    Ok(())
}

fn local_file_info(path: &Path, name: &str, place: Option<&Path>, known_is_dir: Option<bool>, known_size: Option<u64>) -> crate::conflict::FileInfo {
    crate::conflict::FileInfo::local(path).unwrap_or_else(|| {
        let is_dir = known_is_dir.unwrap_or_else(|| path.is_dir());
        crate::conflict::FileInfo {
            name: name.to_string(),
            place: place.map(|p| p.display().to_string()).unwrap_or_default(),
            is_dir,
            size: known_size,
            modified: None,
            kind: crate::conflict::kind_of(name, is_dir, None),
        }
    })
}

fn couldnt_item_msg(move_item: bool, name: &str) -> String {
    if move_item { tr!("ops.couldnt_move_name", name) } else { tr!("ops.couldnt_copy_name", name) }
}

fn couldnt_child_msg(move_item: bool, child_name: &str) -> String {
    if move_item { tr!("ops.couldnt_move_child_name", child_name) } else { tr!("ops.couldnt_copy_child_name", child_name) }
}

fn cleanup_created(dirs: &[PathBuf]) {
    for dir in dirs {
        if dir.is_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn cleanup_moved_sources(plan: &MergePlan, remove_root: Option<&Path>) -> Result<(), String> {
    for f in &plan.move_files {
        if let Err(e) = std::fs::remove_file(f) {
            let child_name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
            return Err(tr!("ops.child_name_was_copied_but", child_name, error = e));
        }
    }
    for (s, _) in &plan.fresh_dirs {
        if let Err(e) = std::fs::remove_dir_all(s) {
            let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
            return Err(tr!("ops.child_name_was_copied_but", child_name, error = e));
        }
    }
    for dir in &plan.merged_dirs {
        let _ = std::fs::remove_dir(dir);
    }
    if let Some(root) = remove_root {
        let _ = std::fs::remove_dir(root);
    }
    Ok(())
}

fn transfer_child_tree(src: &Path, to: &Path, child_name: &str, move_item: bool, prog: &Progress, max_threads: Option<usize>) -> Result<(), String> {
    if move_item {
        if std::fs::rename(src, to).is_err() {
            copy_tree_capped(src, to, prog, max_threads).map_err(|e| failed(e, to, src.is_dir(), &couldnt_child_msg(true, child_name)))?;
            let removed = if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
            removed.map_err(|e| tr!("ops.child_name_was_copied_but", child_name, error = e))?;
        }
    } else {
        copy_tree_capped(src, to, prog, max_threads).map_err(|e| failed(e, to, src.is_dir(), &couldnt_child_msg(false, child_name)))?;
    }
    Ok(())
}

/// Merges multiple existing-folder rows into `dst` using one shared `n`-thread [`copy_files`] pool
/// (analogous to [`transfer_fresh`], preserving cross-folder NTFS interleaving across all merged
/// folders instead of serializing one folder after another).
pub(crate) fn transfer_merged(
    rows: &[(&Path, &Progress)],
    dst: &Path,
    move_item: bool,
    resolver: Option<&crate::conflict::Resolver>,
    n: usize,
    done: &(dyn Fn(usize, Result<TransferOutcome, String>) + Sync),
) {
    let pooled = rows.len() > 1;
    struct Prepared<'a> {
        row_idx: usize,
        src: &'a Path,
        prog: &'a Progress,
        plan: MergePlan,
        kept: bool,
        created_dirs: Vec<PathBuf>,
    }
    // Phase 1: walk each folder's existing merge structure in parallel.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = n.min(rows.len()).max(1);
    let collected: Mutex<Vec<(usize, Result<MergePlan, String>)>> = Mutex::new(Vec::with_capacity(rows.len()));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= rows.len() {
                        break;
                    }
                    let (src, prog) = rows[i];
                    let res = if prog.cancelled() {
                        Err(CANCELLED.into())
                    } else if let Some(name) = src.file_name() {
                        let to = dst.join(name);
                        let mut plan = MergePlan::default();
                        collect_merge(src, &to, prog, &mut plan).map(|()| plan)
                    } else {
                        Err(t!("ops.item_has_no_name").into())
                    };
                    local.push((i, res));
                }
                if !local.is_empty() {
                    collected.lock().unwrap_or_else(|e| e.into_inner()).extend(local);
                }
            });
        }
    });
    let mut walked = collected.into_inner().unwrap_or_else(|e| e.into_inner());
    walked.sort_by_key(|(i, _)| *i);

    // Phase 2: resolve conflicts sequentially in selection order before creating/writing files.
    let mut prepared: Vec<Prepared<'_>> = Vec::with_capacity(walked.len());
    for (i, res) in walked {
        let (src, prog) = rows[i];
        let mut plan = match res {
            Ok(p) => p,
            Err(e) => {
                done(i, Err(e));
                continue;
            }
        };
        let mut kept = false;
        if let Err(e) = resolve_merge_conflicts(&mut plan, prog, resolver, &mut kept, false) {
            done(i, Err(e));
            continue;
        }
        prepared.push(Prepared { row_idx: i, src, prog, plan, kept, created_dirs: Vec::new() });
    }

    // Phase 3: gather any fresh subdirectories across rows (creating their folder skeletons and
    // adding their sizes), then set each row's total size once.
    let mut pool: Vec<(&Progress, Vec<FileTask>)> = Vec::with_capacity(prepared.len());
    let mut meta_pool: Vec<Prepared<'_>> = Vec::with_capacity(prepared.len());
    for mut item in prepared {
        let mut failed_gather: Option<String> = None;
        let fresh_dirs = item.plan.fresh_dirs.clone();
        for (s, d) in &fresh_dirs {
            let mut bytes = 0u64;
            let mut made = false;
            let res = gather(s, d, item.prog, &mut item.plan.files, &mut bytes, &mut made, 1);
            if made {
                item.created_dirs.push(d.clone());
            }
            item.plan.total_bytes = item.plan.total_bytes.saturating_add(bytes);
            if let Err(e) = res {
                if e.kind() == std::io::ErrorKind::Interrupted || item.prog.cancelled() {
                    cleanup_created(&item.created_dirs);
                    failed_gather = Some(CANCELLED.into());
                } else {
                    let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let what = couldnt_child_msg(move_item, &child_name);
                    failed_gather = Some(format!("{what}: {e}"));
                }
                break;
            }
        }
        if let Some(err) = failed_gather {
            done(item.row_idx, Err(err));
            continue;
        }
        item.prog.size(item.plan.total_bytes);
        if item.plan.files.is_empty() {
            let began = (if pooled { item.prog.begin_pooled() } else { item.prog.begin() }) && !item.prog.cancelled();
            if !began {
                cleanup_created(&item.created_dirs);
                done(item.row_idx, Err(CANCELLED.into()));
                continue;
            }
            if move_item && let Err(e) = cleanup_moved_sources(&item.plan, (!item.kept).then_some(item.src)) {
                done(item.row_idx, Err(e));
                continue;
            }
            done(item.row_idx, Ok(TransferOutcome::Merged));
            continue;
        }
        let files = std::mem::take(&mut item.plan.files);
        pool.push((item.prog, files));
        meta_pool.push(item);
    }

    // Phase 4: copy every merged folder's files in one shared interleaved pool.
    copy_files(
        &pool,
        n,
        &|r| {
            if pooled {
                pool[r].0.begin_pooled();
            } else {
                pool[r].0.begin();
            }
        },
        &|r, res| {
            let item = &meta_pool[r];
            let outcome = match res {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted || item.prog.cancelled() => {
                    cleanup_created(&item.created_dirs);
                    Err(CANCELLED.into())
                }
                Err(e) => {
                    let name = item.src.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let what = couldnt_item_msg(move_item, &name);
                    Err(format!("{what}: {e}"))
                }
                Ok(()) => {
                    if move_item {
                        cleanup_moved_sources(&item.plan, (!item.kept).then_some(item.src)).map(|()| TransferOutcome::Merged)
                    } else {
                        Ok(TransferOutcome::Merged)
                    }
                }
            };
            done(item.row_idx, outcome);
        },
    );
    if pooled && let Some((_, prog)) = rows.iter().find(|(_, p)| p.has_wake()) {
        prog.wake_now();
    }
}

/// Merges `src` into existing folder `to` using `n` threads in one shared [`copy_files`] pool:
/// collects fresh files, fresh subdirectories, and conflicting items across the merge tree (using
/// bounded `read_dir` checks on each destination directory), resolves conflicts sequentially in
/// deterministic order (so interactive dialogs still arrive one by one and Cancel aborts before
/// writing), then copies all fresh files, fresh subtrees, and approved file replacements together.
/// On `move_item`, sources are removed only after the parallel copy succeeds whole.
pub(super) fn merge_local_dir_parallel(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    n: usize,
    kept: &mut bool,
) -> Result<(), String> {
    let mut plan = MergePlan::default();
    collect_merge(src, to, prog, &mut plan)?;
    resolve_merge_conflicts(&mut plan, prog, resolver, kept, true)?;

    // Gather fresh subdirectories (creating their folder skeletons) in parallel when multiple exist.
    let mut created_dirs: Vec<PathBuf> = Vec::with_capacity(plan.fresh_dirs.len());
    if !plan.fresh_dirs.is_empty() {
        let mut gather_err: Option<(String, std::io::Error)> = None;
        if plan.fresh_dirs.len() == 1 {
            let (ref s, ref d) = plan.fresh_dirs[0];
            let mut bytes = 0u64;
            let mut made = false;
            let res = gather(s, d, prog, &mut plan.files, &mut bytes, &mut made, n);
            if made {
                created_dirs.push(d.clone());
            }
            if let Err(e) = res {
                let name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                gather_err = Some((name, e));
            }
        } else {
            use std::sync::atomic::AtomicUsize;
            let next = AtomicUsize::new(0);
            let workers = n.min(plan.fresh_dirs.len());
            let stop = AtomicBool::new(false);
            let collected_files: Mutex<Vec<FileTask>> = Mutex::new(Vec::new());
            let collected_dirs: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
            let first_err: Mutex<Option<(String, std::io::Error)>> = Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        let mut local_files = Vec::new();
                        let mut local_dirs = Vec::new();
                        loop {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                break;
                            }
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            let Some((s, d)) = plan.fresh_dirs.get(idx) else { break };
                            let mut bytes = 0u64;
                            let mut made = false;
                            let res = gather(s, d, prog, &mut local_files, &mut bytes, &mut made, 1);
                            if made {
                                local_dirs.push(d.clone());
                            }
                            if let Err(e) = res {
                                let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if g.is_none() {
                                    let name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                    *g = Some((name, e));
                                }
                                stop.store(true, Ordering::Release);
                                break;
                            }
                        }
                        if !local_files.is_empty() {
                            collected_files.lock().unwrap_or_else(|e| e.into_inner()).extend(local_files);
                        }
                        if !local_dirs.is_empty() {
                            collected_dirs.lock().unwrap_or_else(|e| e.into_inner()).extend(local_dirs);
                        }
                    });
                }
            });
            plan.files.extend(collected_files.into_inner().unwrap_or_else(|e| e.into_inner()));
            created_dirs.extend(collected_dirs.into_inner().unwrap_or_else(|e| e.into_inner()));
            gather_err = first_err.into_inner().unwrap_or_else(|e| e.into_inner());
        }
        if prog.cancelled() {
            cleanup_created(&created_dirs);
            return Err(CANCELLED.into());
        }
        if let Some((name, e)) = gather_err {
            if e.kind() == std::io::ErrorKind::Interrupted {
                cleanup_created(&created_dirs);
                return Err(CANCELLED.into());
            }
            let what = couldnt_child_msg(move_item, &name);
            return Err(format!("{what}: {e}"));
        }
    }

    // Copy every fresh file, fresh subtree file, and approved overwrite in one shared pool.
    if !plan.files.is_empty() {
        let result = Mutex::new(Err(std::io::ErrorKind::Interrupted.into()));
        copy_files(&[(prog, std::mem::take(&mut plan.files))], n, &|_| {}, &|_, res| {
            *result.lock().unwrap_or_else(|e| e.into_inner()) = res;
        });
        let res = result.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = res {
            if e.kind() == std::io::ErrorKind::Interrupted || prog.cancelled() {
                cleanup_created(&created_dirs);
                return Err(CANCELLED.into());
            }
            let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let what = couldnt_item_msg(move_item, &name);
            return Err(format!("{what}: {e}"));
        }
    }

    // Move cleanup: every file in the pool arrived whole, so delete moved source files, moved
    // fresh subtrees, and now-empty merged subdirectories (bottom-up; dirs holding skipped items
    // fail `remove_dir` and stay intact).
    if move_item {
        cleanup_moved_sources(&plan, None)?;
    }
    Ok(())
}

fn merge_local_dir_in_turn(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
    kept: &mut bool,
) -> Result<(), String> {
    use crate::conflict::{self, Decision};
    let entries = std::fs::read_dir(src).map_err(|e| tr!("ops.couldnt_read_src_error", src = src.display(), error = e))?;
    for entry in entries {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let entry = entry.map_err(|e| tr!("ops.couldnt_read_src_error", src = src.display(), error = e))?;
        let child_src = entry.path();
        let child_name = entry.file_name().to_string_lossy().into_owned();
        let child_to = to.join(&child_name);
        if !crate::conflict::path_occupied(&child_to) {
            transfer_child_tree(&child_src, &child_to, &child_name, move_item, prog, max_threads)?;
            continue;
        }
        if child_src.is_dir() && child_to.is_dir() {
            let mut sub_kept = false;
            merge_local_dir_in_turn(&child_src, &child_to, move_item, prog, resolver, max_threads, &mut sub_kept)?;
            if sub_kept {
                *kept = true;
            } else if move_item {
                let _ = std::fs::remove_dir(&child_src);
            }
            continue;
        }
        let Some(res) = resolver else {
            let free = unique_in(to, &child_name);
            transfer_child_tree(&child_src, &free, &child_name, move_item, prog, max_threads)?;
            continue;
        };
        let src_info = local_file_info(&child_src, &child_name, Some(src), None, None);
        let dst_info = local_file_info(&child_to, &child_name, Some(to), None, None);
        let free = conflict::numbered_local(to, &child_name, child_src.is_dir(), &|_| false);
        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| child_name.clone());
        let src_ref = (!child_src.is_dir()).then(|| crate::compare::CompareRef::Local(child_src.clone()));
        let dst_ref = (!child_to.is_dir()).then(|| crate::compare::CompareRef::Local(child_to.clone()));
        match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
            Decision::Cancel => return Err(CANCELLED.into()),
            Decision::Skip => {
                *kept = true;
                prog.unsize(measure(&child_src, &|| prog.cancelled()));
            }
            Decision::Replace if !child_src.is_dir() && !child_to.is_dir() => {
                transfer_local_file(&child_src, &child_to, &child_name, move_item, true, prog)?;
            }
            Decision::KeepBoth | Decision::Replace => {
                transfer_child_tree(&child_src, &free, &child_name, move_item, prog, max_threads)?;
            }
        }
    }
    Ok(())
}

/// Moves a file or folder into `dir`, keeping its name; a rename when both are on one disk,
/// a copy then delete across disks.
pub fn move_into(src: &Path, dir: &Path, prog: &Progress) -> Result<PathBuf, String> {
    move_into_capped(src, dir, prog, None)
}

fn move_into_capped(src: &Path, dir: &Path, prog: &Progress, max_threads: Option<usize>) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if src.parent().is_some_and(|p| same_path(p, dir)) {
        return Ok(src.to_path_buf());
    }
    if src.is_dir() && path_within(dir, src) {
        return Err(tr!("common.cant_move_the_folder_name", name));
    }
    let to = dir.join(&name);
    if crate::conflict::path_occupied(&to) {
        return Err(tr!("ops.name_already_exists_in_the", name));
    }
    if std::fs::rename(src, &to).is_ok() {
        return Ok(to);
    }
    copy_tree_capped(src, &to, prog, max_threads).map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_move_name", name)))?;
    let removed = if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
    removed.map(|_| to).map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
}
