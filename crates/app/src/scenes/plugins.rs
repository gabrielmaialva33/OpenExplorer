use std::path::PathBuf;

use crate::model::{Entry, Location};
use crate::{State, actions, plugin_catalog, plugins, settings, showcase};

/// `plugins/games` (no real Desktop), and the right pane holds mock Drive from `showcase`.
pub(crate) fn plugins_options_scene(s: &mut State, subtab: plugin_catalog::SubTab) {
    showcase::main_scene(s);
    s.transfers.clear();
    s.plugins.set_preview_plugins(vec![
        plugins::PreviewPlugin {
            id: "games",
            name: "Games",
            version: Some("2.0"),
            description: Some("Mostra subpastas de jogos como grade de capas com busca automática na Steam e SteamGridDB"),
            permissions: plugins::PluginPermissions {
                read_files: false,
                open_files: false,
                network: vec![
                    "store.steampowered.com".into(),
                    "api.steampowered.com".into(),
                    "shared.fastly.steamstatic.com".into(),
                    "www.steamgriddb.com".into(),
                    "cdn2.steamgriddb.com".into(),
                ],
            },
            granted: plugins::PluginPermissions {
                read_files: false,
                open_files: false,
                network: vec![
                    "store.steampowered.com".into(),
                    "api.steampowered.com".into(),
                    "shared.fastly.steamstatic.com".into(),
                ],
            },
            settings: &[(
                "sgdbApiKey",
                "SteamGridDB API key",
                "Opcional para jogos fora da Steam (steamgriddb.com/profile/preferences/api)",
                true,
            )],
            enabled: true,
            error: None,
        },
        plugins::PreviewPlugin {
            id: "flatten",
            name: "Flatten",
            version: Some("1.0"),
            description: Some("Move os arquivos das subpastas para a pasta atual com confirmação"),
            permissions: Default::default(),
            granted: Default::default(),
            settings: &[],
            enabled: true,
            error: None,
        },
    ]);
    s.plugin_catalog.state = plugin_catalog::CatalogState::Ready(plugin_catalog::Catalog {
        schema: 1,
        site_url: Some("https://github.com/orezraey/OpenExplorer/tree/main/plugins".into()),
        plugins: vec![
            plugin_catalog::CatalogPlugin {
                id: "games".into(),
                name: "Games".into(),
                version: "2.0".into(),
                author: "Open Explorer".into(),
                official: true,
                kind: plugin_catalog::PluginKind::View,
                description: "Show game subfolders as a resizable cover grid with automatic Steam and optional SteamGridDB covers".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Mostra subpastas de jogos como grade de capas com busca automática na Steam e opcional no SteamGridDB".into(),
                )]),
                size_bytes: 28_802,
                permissions: plugins::PluginPermissions {
                    read_files: false,
                    open_files: false,
                    network: vec![
                        "store.steampowered.com".into(),
                        "api.steampowered.com".into(),
                        "shared.fastly.steamstatic.com".into(),
                        "www.steamgriddb.com".into(),
                        "cdn2.steamgriddb.com".into(),
                    ],
                },
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "flatten".into(),
                name: "Flatten".into(),
                version: "1.0".into(),
                author: "Open Explorer".into(),
                official: true,
                kind: plugin_catalog::PluginKind::Action,
                description: "Move files from subfolders into the current folder with confirmation".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Move arquivos de subpastas para a pasta atual com diálogo de confirmação".into(),
                )]),
                size_bytes: 1_006,
                permissions: Default::default(),
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "comic-reader".into(),
                name: "Comic Reader".into(),
                version: "1.2".into(),
                author: "Ana".into(),
                official: false,
                kind: plugin_catalog::PluginKind::View,
                description: "Display comic and manga folder covers with page counts".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Visualização de pastas com capas de mangás/HQs e contagem de páginas".into(),
                )]),
                size_bytes: 4_200,
                permissions: plugins::PluginPermissions {
                    read_files: true,
                    open_files: false,
                    network: Vec::new(),
                },
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "folder-notes".into(),
                name: "Folder Notes".into(),
                version: "0.9".into(),
                author: "Mikael".into(),
                official: false,
                kind: plugin_catalog::PluginKind::View,
                description: "Show README or quick folder notes at the top of a folder".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Painel leve exibindo o README ou notas rápidas dentro da pasta".into(),
                )]),
                size_bytes: 3_150,
                permissions: plugins::PluginPermissions {
                    read_files: true,
                    open_files: false,
                    network: Vec::new(),
                },
                files: Vec::new(),
            },
        ],
    });
    let mut v = settings::OptionsView::open(settings::OptionsTab::Plugins, &s.settings);
    v.plugins.subtab = subtab;
    s.dialog = Some(actions::Dialog::Options(Box::new(v)));
}

pub(crate) fn plugins_permissions_scene(s: &mut State) {
    plugins_options_scene(s, plugin_catalog::SubTab::Installed);
    let steam_declared = plugins::PluginPermissions {
        read_files: true,
        open_files: true,
        network: vec![
            "store.steampowered.com".into(),
            "cdn.akamai.steamstatic.com".into(),
        ],
    };
    let steam_granted = plugins::PluginPermissions {
        read_files: true,
        open_files: false,
        network: vec!["store.steampowered.com".into()],
    };
    s.plugins.set_preview_plugins(vec![
        plugins::PreviewPlugin {
            id: "games",
            name: "Games",
            version: Some("2.0"),
            description: Some("Mostra subpastas de jogos como grade de capas ajustável e lembra o tamanho escolhido"),
            permissions: Default::default(),
            granted: Default::default(),
            settings: &[],
            enabled: true,
            error: None,
        },
        plugins::PreviewPlugin {
            id: "steam-covers",
            name: "Steam Covers",
            version: Some("1.0"),
            description: Some("Busca capas de jogos automaticamente na loja da Steam para subpastas sem imagem"),
            permissions: steam_declared.clone(),
            granted: steam_granted.clone(),
            settings: &[],
            enabled: true,
            error: None,
        },
    ]);
    if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
        opt.plugins.perm_dialog = Some(plugin_catalog::PermissionsDialog::for_installed(
            "steam-covers".into(),
            "Steam Covers".into(),
            steam_declared,
            steam_granted,
        ));
    }
}

pub(crate) fn plugins_settings_scene(s: &mut State) {
    plugins_options_scene(s, plugin_catalog::SubTab::Installed);
    let defs = s
        .plugins
        .iter()
        .find(|p| p.id == "games")
        .map(plugins::Plugin::settings_defs)
        .unwrap_or_default();
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("sgdbApiKey".to_string(), "sgdb_sample_key_9f2a4c".to_string());
    if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
        opt.plugins.settings_dialog = Some(plugin_catalog::SettingsDialog::open(
            "games".into(),
            "Games".into(),
            defs,
            &vals,
        ));
    }
}

pub(crate) fn plugins_games_scene(s: &mut State) {
    fn write_rgb_png(path: &std::path::Path, w: u32, h: u32, top: [u8; 3], bot: [u8; 3], accent: [u8; 3]) {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            let mut crc_buf = Vec::with_capacity(4 + body.len());
            crc_buf.extend_from_slice(tag);
            crc_buf.extend_from_slice(body);
            out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
        }
        let stride = 1 + (w as usize) * 3;
        let mut raw = Vec::with_capacity(stride * (h as usize));
        for y in 0..h {
            raw.push(0);
            let t = y as f32 / (h.saturating_sub(1).max(1) as f32);
            let r0 = (top[0] as f32 * (1.0 - t) + bot[0] as f32 * t) as u8;
            let g0 = (top[1] as f32 * (1.0 - t) + bot[1] as f32 * t) as u8;
            let b0 = (top[2] as f32 * (1.0 - t) + bot[2] as f32 * t) as u8;
            let band = y > h * 3 / 8 && y < h * 5 / 8;
            for x in 0..w {
                if band && x > w / 5 && x < w * 4 / 5 {
                    raw.extend_from_slice(&accent);
                } else {
                    raw.extend_from_slice(&[r0, g0, b0]);
                }
            }
        }
        let mut zlib = vec![0x78, 0x01];
        let mut pos = 0usize;
        while pos < raw.len() {
            let end = (pos + 65_535).min(raw.len());
            let block = &raw[pos..end];
            let last = u8::from(end == raw.len());
            zlib.push(last);
            let len = block.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
            pos = end;
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib);
        chunk(&mut png, b"IEND", &[]);
        let _ = std::fs::write(path, png);
    }

    showcase::main_scene(s);
    s.transfers.clear();
    s.show_tree[0] = false;

    let dir = std::env::temp_dir().join("openexplorer-plugins-games-scene");
    let _ = std::fs::remove_dir_all(&dir);
    type CoverPalette = ([u8; 3], [u8; 3], [u8; 3]);
    let games: [(&str, Option<CoverPalette>); 8] = [
        ("Ember Keep", Some(([224, 96, 32], [68, 20, 12], [250, 198, 92]))),
        ("Frostline", Some(([178, 222, 250], [64, 134, 210], [240, 248, 255]))),
        ("Hollow Peaks", Some(([36, 58, 98], [180, 132, 82], [236, 212, 168]))),
        ("Lantern Road", None),
        ("Moss & Iron", Some(([68, 106, 54], [28, 46, 24], [164, 186, 138]))),
        ("Neon Drift", Some(([38, 12, 68], [186, 36, 148], [64, 236, 224]))),
        ("Paper Knights", Some(([236, 224, 196], [198, 182, 146], [162, 36, 32]))),
        ("Quiet Orbit", Some(([18, 28, 52], [32, 60, 96], [220, 228, 242]))),
    ];
    let mut entries = Vec::new();
    for (name, palette) in games {
        let sub = dir.join(name);
        let _ = std::fs::create_dir_all(&sub);
        if let Some((top, bot, accent)) = palette {
            write_rgb_png(&sub.join("cover.png"), 232, 348, top, bot, accent);
        }
        entries.push(Entry {
            id: name.into(),
            name: name.into(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        });
    }
    s.panes[0].go(Location::Local(dir));
    s.panes[0].set_entries(Ok(entries));
    s.panes[0].free = Some(684_500_000_000);
    s.plugins.set_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins"));
    s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
}

pub(crate) fn plugins_flatten_confirm_scene(s: &mut State) {
    showcase::main_scene(s);
    s.transfers.clear();
    let folders = vec![
        ("Ember Keep".into(), 31),
        ("Hollow Peaks".into(), 24),
        ("Neon Drift".into(), 19),
        ("Tidebound".into(), 12),
        ("Frostline".into(), 9),
        ("Moss & Iron".into(), 8),
        ("Paper Knights".into(), 6),
        ("Quiet Orbit".into(), 5),
        ("Lantern Road".into(), 4),
        ("Cinder Vale".into(), 3),
        ("Copper Harbor".into(), 2),
        ("Starfall Watch".into(), 2),
        ("Echo Ridge".into(), 2),
        ("Ashwood".into(), 1),
    ];
    s.dialog = Some(actions::Dialog::PluginMove(Box::new(plugins::MovePrompt::preview(
        "Flatten".into(),
        PathBuf::from("Games"),
        128,
        folders,
    ))));
}
