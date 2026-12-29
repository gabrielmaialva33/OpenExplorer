//! JS host bindings (`@openexplorer`), module metadata parsing, and `ui.image` node for plugins.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use rune::{El, Image, ImageCache, Waker, el};
use rune_psychoscript::{Data, Host, HostNode, JsError, JsObj, LogLevel, NodeArgs, Script, ScriptOptions, Sources, Val};

use super::fetch::{
    FetchImageError, MAX_IMAGE_DIMENSION, MAX_IMAGE_FETCH_BYTES, fetch_confined, fetch_image_bytes_confined,
    parse_fetch_options, parse_fetch_origin, prune_image_cache_dir,
};
use super::sandbox::{
    check_action_confined_path, check_confined_lexical, data_to_json, effective_perms, effective_roots,
    json_to_data, list_dir_confined, load_plugin_storage, read_text_confined, validate_move_request,
    verify_image_path, walk_dir_confined,
};
use super::remote::{
    MAX_PLUGIN_INPUTS_PER_PLUGIN, MAX_TRANSFER_GROUPS, MAX_TRANSFER_SOURCES, PluginInputSync,
    RawTransferGroup, TransferPrompt, clamp_input_text, input_prefix, is_valid_input_id,
    validate_transfer_batch,
};
use super::{
    CommandScope, LoadedMeta, MAX_NETWORK_HOSTS, MAX_PLUGIN_SETTINGS, MAX_STORAGE_BYTES, MAX_STORAGE_KEYS,
    MovePrompt, PendingGuard, PluginAction, PluginCommand, PluginPermissions, PluginSettingDef,
    REMOTE_IMAGE_RETRY_COOLDOWN, RemoteImageCache, VerifyState, atomic_write_bytes, clean_meta_str,
    draw_scaled_image, move_result_queued, sanitize_setting_defs, scrub_secrets,
};

#[derive(Clone)]
pub(super) struct HostCtx {
    pub(super) id: String,
    pub(super) meta: Rc<RefCell<LoadedMeta>>,
    pub(super) allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
    pub(super) action_roots: Arc<Mutex<Vec<PathBuf>>>,
    pub(super) roots_gen: Arc<AtomicU64>,
    pub(super) verify_ver: Arc<AtomicU64>,
    pub(super) verified_images: Arc<Mutex<HashMap<(u64, String), VerifyState>>>,
    pub(super) remote_images: Arc<Mutex<RemoteImageCache>>,
    pub(super) declared_perms: Arc<Mutex<PluginPermissions>>,
    pub(super) granted_perms: Arc<Mutex<PluginPermissions>>,
    pub(super) setting_defs: Arc<Mutex<Vec<PluginSettingDef>>>,
    pub(super) setting_values: Arc<Mutex<BTreeMap<String, String>>>,
    pub(super) alive: Arc<AtomicBool>,
    pub(super) cache_lock: Arc<Mutex<()>>,
    pub(super) pending_ops: Arc<AtomicUsize>,
    pub(super) pending_images: Rc<RefCell<Vec<Image>>>,
    pub(super) images: Option<Rc<ImageCache>>,
    pub(super) waker: Option<Waker>,
    pub(super) outbox: Option<Sender<crate::Msg>>,
    pub(super) storage_path: Option<PathBuf>,
    pub(super) image_cache_dir: Option<PathBuf>,
    pub(super) last_error: Arc<Mutex<Option<String>>>,
    pub(super) input_sync: Rc<RefCell<PluginInputSync>>,
}

pub(super) fn load_script(folder: &Path, hctx: HostCtx) -> Result<Script, String> {
    let sources = Sources::from_dir(folder).map_err(|err| {
        openexplorer_gdrive::log(&format!("plugin {}: failed to read sources: {err}", hctx.id));
        err.to_string()
    })?;

    let log_id = hctx.id.clone();
    let scrub_defs = hctx.setting_defs.clone();
    let scrub_vals = hctx.setting_values.clone();
    let last_err_log = hctx.last_error.clone();
    let waker_log = hctx.waker.clone();

    let setup_ctx = hctx.clone();
    let start_ctx = hctx.clone();
    let img_ctx = hctx.clone();
    let input_ctx = hctx.clone();

    let opts = ScriptOptions::new()
        .on_log(move |level, msg| {
            if matches!(level, LogLevel::Warn | LogLevel::Error) {
                let clean = scrub_secrets(msg, &scrub_defs, &scrub_vals);
                openexplorer_gdrive::log(&format!("plugin {log_id}: {clean}"));
                if level == LogLevel::Error {
                    *last_err_log.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{log_id}: {clean}"));
                    if let Some(waker) = &waker_log {
                        waker();
                    }
                }
            }
        })
        .setup(move |host| register_host_module(host, setup_ctx.clone()))
        .start(move |ctx, mod_val, _| {
            parse_loaded_meta(ctx, mod_val, &start_ctx);
            Ok(())
        })
        .node(
            HostNode::new("image", move |args| build_image_node(args, &img_ctx))
                .props(|name| matches!(name, "path" | "url" | "w" | "h" | "radius")),
        )
        .node(
            HostNode::new("input", move |args| build_input_node(args, &input_ctx))
                .props(|name| {
                    matches!(
                        name,
                        "id" | "value" | "placeholder" | "disabled" | "w" | "h" | "icon" | "loading" | "onChange" | "onSubmit"
                    )
                }),
        );
    let opts = super::ui_nodes::register_ui_nodes(opts);

    let script = Script::with_options(&hctx.id, sources, opts);
    if let Some(waker) = &hctx.waker {
        script.set_waker(waker.clone());
    }
    if let Some(err) = script.error() {
        openexplorer_gdrive::log(&format!("plugin {}: failed to start: {err}", hctx.id));
    }
    Ok(script)
}

fn register_path_action(
    host: &mut Host<'_>,
    name: &'static str,
    need_dir: bool,
    require_open_perm: bool,
    h: HostCtx,
) -> Result<Val, JsError> {
    let type_err = format!("{name}(path): expected string path");
    host.async_function(name, move |ctx, args, done| {
        let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error(type_err.clone()));
        };
        if require_open_perm && !effective_perms(&h.declared_perms, &h.granted_perms).open_files {
            done.reject("permission required: openFiles");
            return Ok(());
        }
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let dec_bg = h.declared_perms.clone();
        let gr_bg = h.granted_perms.clone();
        let id_bg = h.id.clone();
        let outbox_bg = h.outbox.clone();
        let waker_bg = h.waker.clone();
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            if require_open_perm && !effective_perms(&dec_bg, &gr_bg).open_files {
                done.reject("permission required: openFiles");
                drop(guard);
                return;
            }
            match check_action_confined_path(Path::new(&raw_path), &roots, need_dir) {
                Ok(path) => {
                    let action = if need_dir {
                        PluginAction::Navigate {
                            plugin_id: id_bg,
                            path,
                            completer: Some(done),
                            guard: Some(guard),
                        }
                    } else {
                        PluginAction::Open {
                            plugin_id: id_bg,
                            path,
                            completer: Some(done),
                            guard: Some(guard),
                        }
                    };
                    send_plugin_action(outbox_bg, waker_bg, action);
                }
                Err(err) => {
                    done.reject(err);
                    drop(guard);
                }
            }
        });
        Ok(())
    })
}

fn register_host_module(host: &mut Host<'_>, hctx: HostCtx) -> Result<(), JsError> {
    let initial_storage = hctx
        .storage_path
        .as_deref()
        .map(load_plugin_storage)
        .unwrap_or_default();
    let storage_map = Arc::new(Mutex::new(initial_storage));

    let h = hctx.clone();
    let list_fn = host.async_function("list", move |ctx, args, done| {
        let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error("list(path): expected string path"));
        };
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            let res = list_dir_confined(Path::new(&raw_path), &roots);
            drop(guard);
            match res {
                Ok(items) => done.complete(Data::List(items)),
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })?;

    let h = hctx.clone();
    let walk_fn = host.async_function("walk", move |ctx, args, done| {
        let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error("walk(path): expected string path"));
        };
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            let res = walk_dir_confined(Path::new(&raw_path), &roots, || done.is_live());
            drop(guard);
            match res {
                Ok(items) => done.complete(Data::List(items)),
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })?;

    let h = hctx.clone();
    let move_fn = host.async_function("move", move |ctx, args, done| {
        let Some(arr_val) = args.first().copied() else {
            return Err(JsError::type_error("move(paths, to): expected array of string paths and string destination"));
        };
        let Some(len) = ctx.array_len(arr_val) else {
            return Err(JsError::type_error("move(paths, to): expected array of string paths"));
        };
        let Some(raw_to) = args.get(1).copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error("move(paths, to): expected string destination"));
        };
        if raw_to.trim().is_empty() {
            return Err(JsError::type_error("move(paths, to): expected non-empty destination path"));
        }
        let mut raw_paths = Vec::with_capacity(len);
        for i in 0..len {
            let Some(elem) = ctx.array_get(arr_val, i) else {
                return Err(JsError::type_error("move(paths, to): expected array of string paths"));
            };
            let Some(s) = ctx.as_str(elem) else {
                return Err(JsError::type_error("move(paths, to): every path must be a string"));
            };
            if s.trim().is_empty() {
                return Err(JsError::type_error("move(paths, to): paths must not be empty"));
            }
            raw_paths.push(s);
        }
        let plugin_name = h.meta.borrow().name.clone();
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let outbox_bg = h.outbox.clone();
        let waker_bg = h.waker.clone();
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            match validate_move_request(&raw_paths, &raw_to, &roots) {
                Ok(v) if v.sources.is_empty() => {
                    drop(guard);
                    done.complete(move_result_queued(0));
                }
                Ok(v) => {
                    let Some(outbox) = outbox_bg else {
                        drop(guard);
                        done.reject("host unavailable");
                        return;
                    };
                    let count = v.sources.len();
                    let prompt = MovePrompt {
                        plugin_name,
                        file_count: count,
                        sources: v.sources,
                        dst: v.dst,
                        folders: v.folders,
                        reload: v.reload,
                        completer: Some(done),
                    };
                    match outbox.send(crate::Msg::PluginMove(Box::new(prompt))) {
                        Ok(()) => {
                            drop(guard);
                            if let Some(waker) = &waker_bg {
                                waker();
                            }
                        }
                        Err(std::sync::mpsc::SendError(crate::Msg::PluginMove(mut rejected))) => {
                            drop(guard);
                            if let Some(c) = rejected.completer.take() {
                                c.reject("host unavailable");
                            }
                        }
                        Err(_) => {}
                    }
                }
                Err(err) => {
                    drop(guard);
                    done.reject(err);
                }
            }
        });
        Ok(())
    })?;

    let h = hctx.clone();
    let read_text_fn = host.async_function("readText", move |ctx, args, done| {
        let Some(raw_path) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error("readText(path): expected string path"));
        };
        if !effective_perms(&h.declared_perms, &h.granted_perms).read_files {
            done.reject("permission required: readFiles");
            return Ok(());
        }
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let dec_bg = h.declared_perms.clone();
        let gr_bg = h.granted_perms.clone();
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            if !effective_perms(&dec_bg, &gr_bg).read_files {
                drop(guard);
                done.reject("permission required: readFiles");
                return;
            }
            let res = read_text_confined(Path::new(&raw_path), &roots);
            if !effective_perms(&dec_bg, &gr_bg).read_files {
                drop(guard);
                done.reject("permission required: readFiles");
                return;
            }
            drop(guard);
            match res {
                Ok(text) => done.complete(Data::String(text)),
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })?;

    let open_fn = register_path_action(host, "open", false, true, hctx.clone())?;
    let navigate_fn = register_path_action(host, "navigate", true, false, hctx.clone())?;
    let pick_folder_fn = register_pick_folder(host, hctx.clone())?;
    let transfer_fn = register_transfer(host, hctx.clone())?;

    let h = hctx.clone();
    let fetch_fn = host.async_function("fetch", move |ctx, args, done| {
        let Some(raw_url) = args.first().copied().and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error("fetch(url, options?): expected string url"));
        };
        let opts = parse_fetch_options(ctx, args.get(1).copied())?;
        let dec_bg = h.declared_perms.clone();
        let gr_bg = h.granted_perms.clone();
        let alive_bg = h.alive.clone();
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() || !alive_bg.load(Ordering::Acquire) {
                return;
            }
            let res = fetch_confined(
                &raw_url,
                opts,
                || effective_perms(&dec_bg, &gr_bg),
                || done.is_live() && alive_bg.load(Ordering::Acquire),
            );
            drop(guard);
            match res {
                Ok(data) => done.complete(data),
                Err(err) => done.reject(err),
            }
        });
        Ok(())
    })?;

    let st_get = storage_map.clone();
    let storage_get_fn = host.ctx().new_local_fn("get", move |ctx, args| {
        let Some(key) = ctx.as_str(args.get(0)) else {
            return Err(ctx.type_error("storage.get(key): expected string key"));
        };
        let map = st_get.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key) {
            Some(v) => Ok(json_to_data(v, 0).to_val(ctx)),
            None => Ok(Val::UNDEFINED),
        }
    });

    let st_set = storage_map.clone();
    let path_set = hctx.storage_path.clone();
    let storage_set_fn = host.ctx().new_local_fn("set", move |ctx, args| {
        let Some(key) = ctx.as_str(args.get(0)) else {
            return Err(ctx.type_error("storage.set(key, val): expected string key"));
        };
        if key.is_empty() || key.len() > 64 || key.chars().any(char::is_control) {
            return Err(ctx.type_error("storage.set(key, val): invalid key"));
        }
        let mut budget = MAX_STORAGE_BYTES * 2;
        let json_val = data_to_json(&Data::from_val(ctx, args.get(1)), 0, &mut budget)
            .map_err(|e| ctx.error(&e))?;
        let mut guard = st_set.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        next.insert(key, json_val);
        if next.len() > MAX_STORAGE_KEYS {
            return Err(ctx.error("plugin storage key limit exceeded"));
        }
        let serialized = serde_json::to_vec(&next).map_err(|e| ctx.error(&e.to_string()))?;
        if serialized.len() > MAX_STORAGE_BYTES {
            return Err(ctx.error("plugin storage size limit exceeded"));
        }
        if let Some(p) = &path_set {
            atomic_write_bytes(p, &serialized, false).map_err(|e| ctx.error(&e))?;
        }
        *guard = next;
        Ok(Val::UNDEFINED)
    });

    let st_rm = storage_map.clone();
    let path_rm = hctx.storage_path.clone();
    let storage_rm_fn = host.ctx().new_local_fn("remove", move |ctx, args| {
        let Some(key) = ctx.as_str(args.get(0)) else {
            return Err(ctx.type_error("storage.remove(key): expected string key"));
        };
        let mut guard = st_rm.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.contains_key(&key) {
            return Ok(Val::UNDEFINED);
        }
        let mut next = guard.clone();
        next.remove(&key);
        let serialized = serde_json::to_vec(&next).map_err(|e| ctx.error(&e.to_string()))?;
        if let Some(p) = &path_rm {
            atomic_write_bytes(p, &serialized, false).map_err(|e| ctx.error(&e))?;
        }
        *guard = next;
        Ok(Val::UNDEFINED)
    });

    let get_k = host.ctx().key("get");
    let set_k = host.ctx().key("set");
    let rm_k = host.ctx().key("remove");
    let storage_obj = host.ctx().new_object_with(&[
        (get_k, storage_get_fn),
        (set_k, storage_set_fn),
        (rm_k, storage_rm_fn),
    ]);

    let sdefs_get = hctx.setting_defs.clone();
    let svals_get = hctx.setting_values.clone();
    let settings_get_fn = host.ctx().new_local_fn("get", move |ctx, args| {
        let Some(key) = ctx.as_str(args.get(0)) else {
            return Err(ctx.type_error("settings.get(key): expected string key"));
        };
        let declared = sdefs_get
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|d| d.id == key);
        if !declared {
            return Ok(Val::UNDEFINED);
        }
        let vals = svals_get.lock().unwrap_or_else(|e| e.into_inner());
        match vals.get(&key) {
            Some(v) if !v.is_empty() => Ok(Data::String(v.clone()).to_val(ctx)),
            _ => Ok(Val::UNDEFINED),
        }
    });
    let sget_k = host.ctx().key("get");
    let settings_obj = host.ctx().new_object_with(&[(sget_k, settings_get_fn)]);

    let list_k = host.ctx().key("list");
    let walk_k = host.ctx().key("walk");
    let move_k = host.ctx().key("move");
    let read_text_k = host.ctx().key("readText");
    let open_k = host.ctx().key("open");
    let nav_k = host.ctx().key("navigate");
    let pick_folder_k = host.ctx().key("pickFolder");
    let transfer_k = host.ctx().key("transfer");
    let fetch_k = host.ctx().key("fetch");
    let storage_k = host.ctx().key("storage");
    let settings_k = host.ctx().key("settings");
    let mod_obj = host.ctx().new_object_with(&[
        (list_k, list_fn),
        (walk_k, walk_fn),
        (move_k, move_fn),
        (read_text_k, read_text_fn),
        (open_k, open_fn),
        (nav_k, navigate_fn),
        (pick_folder_k, pick_folder_fn),
        (transfer_k, transfer_fn),
        (fetch_k, fetch_fn),
        (storage_k, storage_obj),
        (settings_k, settings_obj),
    ]);
    host.register_module("@openexplorer", mod_obj);
    Ok(())
}

fn parse_loaded_meta(
    ctx: &mut rune_psychoscript::bridge::HostCtx<'_>,
    mod_val: Val,
    h: &HostCtx,
) {
    let mut next = LoadedMeta {
        name: h.id.clone(),
        version: None,
        description: None,
        permissions: PluginPermissions::default(),
        settings: Vec::new(),
        commands: Vec::new(),
    };
    if let Some(obj) = JsObj::pin(ctx, mod_val) {
        if let Some(name) = obj
            .get_str(ctx, "name")
            .map(|s| clean_meta_str(&s, 128))
            .filter(|s| !s.is_empty())
        {
            next.name = name;
        }
        next.version = obj
            .get_str(ctx, "version")
            .map(|s| clean_meta_str(&s, 64))
            .filter(|s| !s.is_empty());
        next.description = obj
            .get_str(ctx, "description")
            .map(|s| clean_meta_str(&s, 512))
            .filter(|s| !s.is_empty());
        if let Some(perms_val) = obj.get(ctx, "permissions")
            && let Some(perms_obj) = JsObj::pin(ctx, perms_val)
        {
            let read_files = perms_obj
                .get(ctx, "readFiles")
                .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
            let open_files = perms_obj
                .get(ctx, "openFiles")
                .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
            let write_remote = perms_obj
                .get(ctx, "writeRemote")
                .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
            let mut network = Vec::new();
            if let Some(net_val) = perms_obj.get(ctx, "network")
                && let Some(len) = ctx.array_len(net_val)
            {
                for i in 0..len.min(MAX_NETWORK_HOSTS * 2) {
                    if let Some(elem) = ctx.array_get(net_val, i)
                        && let Some(s) = ctx.as_str(elem)
                    {
                        network.push(s);
                    }
                }
            }
            next.permissions = PluginPermissions {
                read_files,
                open_files,
                write_remote,
                network,
            }
            .normalized();
        }
        if let Some(s_val) = obj.get(ctx, "settings")
            && let Some(len) = ctx.array_len(s_val)
        {
            let mut raw_settings = Vec::with_capacity(len.min(MAX_PLUGIN_SETTINGS * 2));
            for i in 0..len.min(MAX_PLUGIN_SETTINGS * 2) {
                let Some(item_val) = ctx.array_get(s_val, i) else { continue };
                let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                let Some(sid) = item.get_str(ctx, "id") else { continue };
                let label = item.get_str(ctx, "label").unwrap_or_default();
                let description = item.get_str(ctx, "description").unwrap_or_default();
                let secret = item
                    .get(ctx, "secret")
                    .is_some_and(|v| Data::from_val(ctx, v).as_bool() == Some(true));
                raw_settings.push(PluginSettingDef {
                    id: sid,
                    label,
                    description,
                    secret,
                });
            }
            next.settings = sanitize_setting_defs(raw_settings);
        }
        if let Some(arr) = obj.get(ctx, "commands")
            && let Some(len) = ctx.array_len(arr)
        {
            for i in 0..len {
                let Some(item_val) = ctx.array_get(arr, i) else { continue };
                let Some(item) = JsObj::pin(ctx, item_val) else { continue };
                let Some(cmd_id) = item.get_str(ctx, "id") else { continue };
                let Some(label) = item.get_str(ctx, "label") else { continue };
                let scope = match item.get_str(ctx, "scope").as_deref() {
                    Some("selection") => CommandScope::Selection,
                    Some("any") => CommandScope::Any,
                    _ => CommandScope::Folder,
                };
                let view = item.get_fn(ctx, "view");
                let run = item.get_fn(ctx, "run");
                let on_zoom = item.get_fn(ctx, "onZoom");
                next.commands.push(PluginCommand {
                    id: cmd_id,
                    label,
                    scope,
                    view,
                    run,
                    on_zoom,
                });
            }
        }
    }
    *h.declared_perms.lock().unwrap_or_else(|e| e.into_inner()) = next.permissions.clone();
    *h.setting_defs.lock().unwrap_or_else(|e| e.into_inner()) = next.settings.clone();
    *h.meta.borrow_mut() = next;
}

fn build_image_node(args: &mut NodeArgs, h: &HostCtx) -> Result<El, String> {
    let raw_path = args.string("path").unwrap_or("").to_owned();
    let raw_url = args.string("url").unwrap_or("").to_owned();
    let w = args.number("w").unwrap_or(0.0).max(0.0) as f32;
    let h_px = args.number("h").unwrap_or(0.0).max(0.0) as f32;
    let radius = args.number("radius").unwrap_or(0.0).max(0.0) as f32;
    let mut node = el().size(w, h_px);
    if radius > 0.0 {
        node = node.radius(radius);
    }
    if w <= 0.0 || h_px <= 0.0 {
        return Ok(node);
    }
    if !raw_path.is_empty() {
        let roots = h.allowed_roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !check_confined_lexical(Path::new(&raw_path), &roots) {
            return Ok(node);
        }
        let roots_ver = h.roots_gen.load(Ordering::Acquire);
        let key = (roots_ver, raw_path.clone());
        let state = {
            let mut map = h.verified_images.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&key) {
                Some(existing.clone())
            } else {
                map.insert(key.clone(), VerifyState::Pending);
                None
            }
        };
        match state {
            Some(VerifyState::Allowed(canon)) => {
                node = draw_scaled_image(&h.images, &canon, w, h_px, node, &h.pending_images);
            }
            Some(VerifyState::Pending | VerifyState::Denied | VerifyState::Cooldown(_)) => {}
            None => {
                let verified_bg = h.verified_images.clone();
                let gen_bg = h.roots_gen.clone();
                let ver_bg = h.verify_ver.clone();
                let waker_bg = h.waker.clone();
                let guard = PendingGuard::new(&h.pending_ops);
                rune_psychoscript::spawn_blocking(move || {
                    let result = verify_image_path(Path::new(&raw_path), &roots);
                    let mut inserted = false;
                    {
                        let mut map = verified_bg.lock().unwrap_or_else(|e| e.into_inner());
                        if gen_bg.load(Ordering::Acquire) == roots_ver {
                            let next = match result {
                                Ok(canon) => VerifyState::Allowed(canon),
                                Err(_) => VerifyState::Denied,
                            };
                            map.insert(key, next);
                            ver_bg.fetch_add(1, Ordering::Release);
                            inserted = true;
                        }
                    }
                    drop(guard);
                    if inserted && let Some(waker) = &waker_bg {
                        waker();
                    }
                });
            }
        }
        return Ok(node);
    }
    if raw_url.is_empty() || !h.alive.load(Ordering::Acquire) {
        return Ok(node);
    }
    let Ok((host, _, _)) = parse_fetch_origin(&raw_url) else {
        return Ok(node);
    };
    if !effective_perms(&h.declared_perms, &h.granted_perms).is_network_allowed(&host) {
        return Ok(node);
    }
    let Some(cache_dir) = h.image_cache_dir.clone() else {
        return Ok(node);
    };
    let state = {
        let mut map = h.remote_images.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&raw_url) {
            Some(VerifyState::Cooldown(until)) if std::time::Instant::now() >= until => {
                map.insert(raw_url.clone(), VerifyState::Pending);
                None
            }
            Some(existing) => Some(existing),
            None => {
                map.insert(raw_url.clone(), VerifyState::Pending);
                None
            }
        }
    };
    match state {
        Some(VerifyState::Allowed(cached_path)) => {
            node = draw_scaled_image(&h.images, &cached_path, w, h_px, node, &h.pending_images);
        }
        Some(VerifyState::Pending | VerifyState::Denied | VerifyState::Cooldown(_)) => {}
        None => {
            let remote_bg = h.remote_images.clone();
            let dec_bg = h.declared_perms.clone();
            let gr_bg = h.granted_perms.clone();
            let alive_bg = h.alive.clone();
            let cache_lock_bg = h.cache_lock.clone();
            let ver_bg = h.verify_ver.clone();
            let waker_bg = h.waker.clone();
            let guard = PendingGuard::new(&h.pending_ops);
            rune_psychoscript::spawn_blocking(move || {
                use sha2::Digest as _;
                let (outcome, evicted) = if !alive_bg.load(Ordering::Acquire)
                    || !effective_perms(&dec_bg, &gr_bg).is_network_allowed(&host)
                {
                    (None, Vec::new())
                } else {
                    let hash = hex::encode(sha2::Sha256::digest(raw_url.as_bytes()));
                    let dest = cache_dir.join(format!("{hash}.img"));
                    let valid_existing = std::fs::symlink_metadata(&dest)
                        .ok()
                        .is_some_and(|m| {
                            !m.file_type().is_symlink()
                                && m.is_file()
                                && m.len() <= MAX_IMAGE_FETCH_BYTES as u64
                                && imagesize::size(&dest).is_ok_and(|sz| {
                                    (1..=MAX_IMAGE_DIMENSION).contains(&sz.width)
                                        && (1..=MAX_IMAGE_DIMENSION).contains(&sz.height)
                                })
                        });
                    if valid_existing {
                        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&dest) {
                            let _ = f.set_modified(std::time::SystemTime::now());
                        }
                        (Some(VerifyState::Allowed(dest)), Vec::new())
                    } else {
                        match fetch_image_bytes_confined(
                            &raw_url,
                            || effective_perms(&dec_bg, &gr_bg),
                            || alive_bg.load(Ordering::Acquire),
                        ) {
                            Ok(bytes) => {
                                if !alive_bg.load(Ordering::Acquire)
                                    || !effective_perms(&dec_bg, &gr_bg).is_network_allowed(&host)
                                {
                                    (None, Vec::new())
                                } else {
                                    let _cache_guard =
                                        cache_lock_bg.lock().unwrap_or_else(|e| e.into_inner());
                                    if !alive_bg.load(Ordering::Acquire) {
                                        (None, Vec::new())
                                    } else if atomic_write_bytes(&dest, &bytes, false).is_ok() {
                                        let evicted = prune_image_cache_dir(&cache_dir, Some(&dest));
                                        (Some(VerifyState::Allowed(dest)), evicted)
                                    } else {
                                        (
                                            Some(VerifyState::Cooldown(
                                                std::time::Instant::now() + REMOTE_IMAGE_RETRY_COOLDOWN,
                                            )),
                                            Vec::new(),
                                        )
                                    }
                                }
                            }
                            Err(FetchImageError::Permanent) => (Some(VerifyState::Denied), Vec::new()),
                            Err(FetchImageError::Transient) => (
                                Some(VerifyState::Cooldown(
                                    std::time::Instant::now() + REMOTE_IMAGE_RETRY_COOLDOWN,
                                )),
                                Vec::new(),
                            ),
                        }
                    }
                };
                let redraw = matches!(outcome, Some(VerifyState::Allowed(_)));
                {
                    let mut map = remote_bg.lock().unwrap_or_else(|e| e.into_inner());
                    map.remove_paths(&evicted);
                    match outcome {
                        Some(st) => map.insert(raw_url, st),
                        None => map.remove(&raw_url),
                    }
                    if redraw {
                        ver_bg.fetch_add(1, Ordering::Release);
                    }
                }
                drop(guard);
                if redraw && let Some(waker) = &waker_bg {
                    waker();
                }
            });
        }
    }
    Ok(node)
}

fn build_input_node(args: &mut NodeArgs, h: &HostCtx) -> Result<El, String> {
    let Some(raw_id) = args.string("id").filter(|id| is_valid_input_id(id)) else {
        return Err("ui.input requires a valid ASCII `id` (1-64 chars)".into());
    };
    let prefix = input_prefix(&h.id);
    let full_key = format!("{prefix}{raw_id}");
    let js_val = args.string("value").map(clamp_input_text);
    let display_edit = {
        let mut sync = h.input_sync.borrow_mut();
        if !sync.last_js_value.contains_key(&full_key)
            && sync.plugin_count(&prefix) >= MAX_PLUGIN_INPUTS_PER_PLUGIN
        {
            return Err("too many ui.input fields for this plugin (max 64)".into());
        }
        if let Some(ref v) = js_val {
            let changed = sync.last_js_value.get(&full_key).map(String::as_str) != Some(v.as_str());
            if changed {
                sync.last_js_value.insert(full_key.clone(), v.clone());
                sync.pending_resets.insert(full_key.clone(), v.clone());
                rune::TextEdit::new(v.clone())
            } else {
                sync.snapshot
                    .get(&full_key)
                    .cloned()
                    .unwrap_or_else(|| rune::TextEdit::new(v.clone()))
            }
        } else {
            sync.last_js_value.entry(full_key.clone()).or_default();
            sync.snapshot
                .get(&full_key)
                .cloned()
                .unwrap_or_else(|| rune::TextEdit::new(""))
        }
    };
    let placeholder = args.string("placeholder").unwrap_or("").to_owned();
    let disabled = args.flag("disabled");
    let w_opt = args
        .number("w")
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| (n as f32).clamp(48.0, 1200.0));
    let h_px = args
        .number("h")
        .filter(|n| n.is_finite())
        .map_or(28.0, |n| (n as f32).clamp(24.0, 44.0));
    let on_change = args.press_later("onChange");
    let on_submit = args.press_later("onSubmit");

    let k = crate::ui::kit(args.dark());
    let pid_edit = h.id.clone();
    let key_edit = full_key.clone();
    let key_chg = full_key.clone();
    let key_sub = full_key.clone();
    let mut input = rune_kit::TextInput::new(&display_edit)
        .width(w_opt)
        .height(h_px)
        .disabled(disabled)
        .on_edit_opt(move |s: &mut crate::State| s.plugins.input_edit_mut(&pid_edit, &key_edit))
        .on_change(move |s: &mut crate::State, tx: &mut rune::Tx| {
            let val = s.plugins.record_input_value(&key_chg);
            if let Some(cb) = &on_change {
                cb.run::<crate::State>(s, tx, vec![("value", Data::String(val))]);
                s.plugins.bump_verify_ver();
            }
        })
        .on_submit(move |s: &mut crate::State, tx: &mut rune::Tx| {
            let val = s.plugins.record_input_value(&key_sub);
            if let Some(cb) = &on_submit {
                cb.run::<crate::State>(s, tx, vec![("value", Data::String(val))]);
                s.plugins.bump_verify_ver();
            }
        });
    if !placeholder.is_empty() {
        input = input.placeholder(placeholder);
    }
    if let Some(glyph) = args.string("icon").and_then(|n| super::ui_nodes::lookup_icon(n, &k)) {
        input = input.leading_icon(glyph).leading_icon_size(14.0);
    }
    if args.flag("loading") {
        input = input.trailing(
            rune_kit::Loader::new()
                .size(14.0)
                .color(k.c.text_accent)
                .build(&k),
        );
    }
    let mut wrap = el().key(full_key).min_w(0.0);
    wrap = match w_opt {
        Some(w) => wrap.w(w),
        None => wrap.w_full(),
    };
    Ok(wrap.child(input.build(&k)))
}

fn register_pick_folder(host: &mut Host<'_>, h: HostCtx) -> Result<Val, JsError> {
    host.async_function("pickFolder", move |ctx, args, done| {
        if !effective_perms(&h.declared_perms, &h.granted_perms).write_remote {
            done.reject("permission required: writeRemote");
            return Ok(());
        }
        let mut title = None;
        let mut initial_token = None;
        if let Some(opts) = args.first().copied().filter(|v| !v.is_nullish()) {
            if !ctx.is_plain_object(opts) {
                return Err(JsError::type_error("pickFolder(options?): options must be an object"));
            }
            if let Some(t_val) = ctx.obj_get_str(opts, "title").filter(|v| !v.is_nullish()) {
                let Some(t_str) = ctx.as_str(t_val) else {
                    return Err(JsError::type_error("pickFolder: title must be a string"));
                };
                let clean = clean_meta_str(&t_str, 96);
                if !clean.is_empty() {
                    title = Some(clean);
                }
            }
            if let Some(i_val) = ctx.obj_get_str(opts, "initial").filter(|v| !v.is_nullish()) {
                let Some(i_str) = ctx.as_str(i_val) else {
                    return Err(JsError::type_error("pickFolder: initial must be a string token"));
                };
                if !i_str.trim().is_empty() {
                    initial_token = Some(i_str.trim().to_string());
                }
            }
        }
        let guard = PendingGuard::new(&h.pending_ops);
        send_plugin_action(
            h.outbox.clone(),
            h.waker.clone(),
            PluginAction::PickFolder {
                plugin_id: h.id.clone(),
                title,
                initial_token,
                completer: Some(done),
                guard: Some(guard),
            },
        );
        Ok(())
    })
}

fn parse_string_array(
    ctx: &mut rune_psychoscript::bridge::HostCtx<'_>,
    val: Val,
    err_msg: &'static str,
    max_len: usize,
) -> Result<Vec<String>, JsError> {
    let Some(len) = ctx.array_len(val) else {
        return Err(JsError::type_error(err_msg));
    };
    if len > max_len {
        return Err(JsError::type_error(format!("{err_msg} (max {max_len})")));
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let Some(elem) = ctx.array_get(val, i).and_then(|v| ctx.as_str(v)) else {
            return Err(JsError::type_error(err_msg));
        };
        out.push(elem);
    }
    Ok(out)
}

fn parse_transfer_group(
    ctx: &mut rune_psychoscript::bridge::HostCtx<'_>,
    obj: Val,
) -> Result<RawTransferGroup, JsError> {
    if !ctx.is_plain_object(obj) {
        return Err(JsError::type_error("transfer: batch entry must be an object"));
    }
    let Some(sources_val) = ctx.obj_get_str(obj, "sources") else {
        return Err(JsError::type_error("transfer: sources must be an array of paths"));
    };
    let sources = parse_string_array(
        ctx,
        sources_val,
        "transfer: sources must be an array of string paths",
        MAX_TRANSFER_SOURCES,
    )?;
    let Some(destination) = ctx
        .obj_get_str(obj, "destination")
        .and_then(|v| ctx.as_str(v))
        .filter(|s| !s.trim().is_empty())
    else {
        return Err(JsError::type_error("transfer: destination must be a non-empty token string"));
    };
    let subfolders = match ctx.obj_get_str(obj, "subfolders").filter(|v| !v.is_nullish()) {
        Some(v) => parse_string_array(
            ctx,
            v,
            "transfer: subfolders must be an array of folder names",
            super::remote::MAX_SUBFOLDER_DEPTH,
        )?,
        None => Vec::new(),
    };
    let mut renames = BTreeMap::new();
    if let Some(r_val) = ctx.obj_get_str(obj, "renames").filter(|v| !v.is_nullish()) {
        if !ctx.is_plain_object(r_val) {
            return Err(JsError::type_error("transfer: renames must be an object"));
        }
        let mut bad: Option<&'static str> = None;
        ctx.obj_for_each(r_val, |k, v| {
            if bad.is_some() {
                return;
            }
            if renames.len() >= MAX_TRANSFER_SOURCES {
                bad = Some("transfer: too many rename entries");
                return;
            }
            let Some(target) = ctx.as_str(v) else {
                bad = Some("transfer: rename values must be strings");
                return;
            };
            renames.insert(k.to_string(), target);
        });
        if let Some(msg) = bad {
            return Err(JsError::type_error(msg));
        }
    }
    Ok(RawTransferGroup {
        destination: destination.trim().to_string(),
        sources,
        subfolders,
        renames,
    })
}

fn register_transfer(host: &mut Host<'_>, h: HostCtx) -> Result<Val, JsError> {
    host.async_function("transfer", move |ctx, args, done| {
        if !effective_perms(&h.declared_perms, &h.granted_perms).write_remote {
            done.reject("permission required: writeRemote");
            return Ok(());
        }
        let Some(req) = args.first().copied().filter(|v| ctx.is_plain_object(*v)) else {
            return Err(JsError::type_error("transfer(req): expected request object"));
        };
        let remove_local = match ctx.obj_get_str(req, "mode").filter(|v| !v.is_nullish()) {
            Some(v) => match ctx.as_str(v).as_deref() {
                Some("move") => true,
                Some("copy") => false,
                _ => return Err(JsError::type_error("transfer: mode must be \"move\" or \"copy\"")),
            },
            None => false,
        };
        let raw_groups = match ctx.obj_get_str(req, "batches").filter(|v| !v.is_nullish()) {
            Some(arr_val) => {
                let Some(len) = ctx.array_len(arr_val) else {
                    return Err(JsError::type_error("transfer: batches must be an array"));
                };
                if len == 0 {
                    return Err(JsError::type_error("transfer: batches must not be empty"));
                }
                if len > MAX_TRANSFER_GROUPS {
                    return Err(JsError::type_error(format!(
                        "transfer: too many batches (max {MAX_TRANSFER_GROUPS})"
                    )));
                }
                let mut groups = Vec::with_capacity(len);
                let mut total_raw_sources = 0usize;
                for i in 0..len {
                    let Some(elem) = ctx.array_get(arr_val, i) else {
                        return Err(JsError::type_error("transfer: batch entry must be an object"));
                    };
                    let group = parse_transfer_group(ctx, elem)?;
                    total_raw_sources = total_raw_sources.saturating_add(group.sources.len());
                    if total_raw_sources > MAX_TRANSFER_SOURCES {
                        return Err(JsError::type_error(format!(
                            "transfer: too many sources across batches (max {MAX_TRANSFER_SOURCES})"
                        )));
                    }
                    groups.push(group);
                }
                groups
            }
            None => vec![parse_transfer_group(ctx, req)?],
        };
        let plugin_id = h.id.clone();
        let plugin_name = h.meta.borrow().name.clone();
        let roots = effective_roots(&h.allowed_roots, &h.action_roots);
        let outbox_bg = h.outbox.clone();
        let waker_bg = h.waker.clone();
        let guard = PendingGuard::new(&h.pending_ops);
        rune_psychoscript::spawn_blocking(move || {
            if !done.is_live() {
                return;
            }
            match validate_transfer_batch(&raw_groups, &roots) {
                Ok((groups, reload)) => {
                    let Some(outbox) = outbox_bg else {
                        drop(guard);
                        done.reject("host unavailable");
                        return;
                    };
                    let prompt = TransferPrompt::new(
                        plugin_id,
                        plugin_name,
                        groups,
                        remove_local,
                        reload,
                        Some(done),
                        Some(guard),
                    );
                    match outbox.send(crate::Msg::PluginTransfer(Box::new(prompt))) {
                        Ok(()) => {
                            if let Some(waker) = &waker_bg {
                                waker();
                            }
                        }
                        Err(std::sync::mpsc::SendError(crate::Msg::PluginTransfer(mut rejected))) => {
                            rejected.settle_err("host unavailable");
                        }
                        Err(_) => {}
                    }
                }
                Err(err) => {
                    drop(guard);
                    done.reject(err);
                }
            }
        });
        Ok(())
    })
}

fn send_plugin_action(
    outbox: Option<Sender<crate::Msg>>,
    waker: Option<Waker>,
    mut action: PluginAction,
) {
    let Some(outbox) = outbox else {
        action.settle_err("host unavailable");
        return;
    };
    match outbox.send(crate::Msg::PluginAction(Box::new(action))) {
        Ok(()) => {
            if let Some(w) = &waker {
                w();
            }
        }
        Err(std::sync::mpsc::SendError(crate::Msg::PluginAction(mut rejected))) => {
            rejected.settle_err("host unavailable");
        }
        Err(_) => {}
    }
}
