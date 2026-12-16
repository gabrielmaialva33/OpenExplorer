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
    let node_ctx = hctx.clone();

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
            HostNode::new("image", move |args| build_image_node(args, &node_ctx))
                .props(|name| matches!(name, "path" | "url" | "w" | "h" | "radius")),
        );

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
