//! The Opções the user picks: appearance, hidden files, local deletion, transfer concurrency
//! and the live activity log. Kept in `settings.json` under the config folder, saved on each
//! change.

use openexplorer_i18n::t;
use rune::{FontSmoothing, Icon, TextEdit};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Light,
    Dark,
    /// As Windows is set; also what an unknown value reads as, so it doesn't reset the rest
    /// (serde wants that variant last).
    #[default]
    #[serde(other)]
    Auto,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Auto, Theme::Light, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Auto => "Auto",
            Theme::Light => t!("settings.light"),
            Theme::Dark => t!("settings.dark"),
        }
    }

    /// Whether to draw dark, given whether Windows is.
    pub fn dark(self, system_dark: bool) -> bool {
        match self {
            Theme::Auto => system_dark,
            Theme::Light => false,
            Theme::Dark => true,
        }
    }
}

/// Which font family powers the UI (`Sans`) while `Mono` always uses the OS monospace stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextFont {
    /// Rune's built-in `Inter` typeface.
    Inter,
    /// Native OS UI typeface (`Segoe UI` on Windows, `San Francisco` on macOS, desktop sans on Linux).
    #[default]
    #[serde(other)]
    System,
}

/// Rune resolves `ui-monospace` natively per OS (`Cascadia Mono`/`Consolas` on Windows,
/// `SF Mono`/`Menlo` on macOS, and `fontconfig`'s `monospace` on Linux).
pub const MONO_STACK: &str = "ui-monospace";

impl TextFont {
    pub const ALL: [TextFont; 2] = [TextFont::System, TextFont::Inter];

    pub fn label(self) -> &'static str {
        match self {
            TextFont::System => t!("common.system"),
            TextFont::Inter => "Inter",
        }
    }

    pub fn families(self) -> (&'static str, &'static str) {
        let sans = match self {
            TextFont::System if cfg!(windows) => "Segoe UI, Inter",
            TextFont::System if cfg!(target_os = "macos") => "System Font, .SF NS, Inter",
            TextFont::System => "Cantarell, Ubuntu, Noto Sans, Liberation Sans, DejaVu Sans, Inter",
            TextFont::Inter => "Inter",
        };
        (sans, MONO_STACK)
    }
}

/// Experimental: which Windows 11 material goes behind the window while `Settings::mica` is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Material {
    /// Mica with the wallpaper's tint stronger, as tabbed apps such as Terminal use.
    MicaAlt,
    /// What lies behind the window, other apps included, blurred.
    Acrylic,
    /// Tinted by the wallpaper, lightly: Windows' material for an app's main window. Last, so
    /// a name it doesn't know reads as Mica rather than losing the whole settings file.
    #[default]
    #[serde(other)]
    Mica,
}

impl Material {
    pub const ALL: [Material; 3] = [Material::Mica, Material::MicaAlt, Material::Acrylic];

    pub fn label(self) -> &'static str {
        match self {
            Material::Mica => "Mica",
            Material::MicaAlt => "Mica Alt",
            Material::Acrylic => "Acrylic",
        }
    }

    pub fn backdrop(self) -> rune::WindowBackdrop {
        match self {
            Material::Mica => rune::WindowBackdrop::Mica,
            Material::MicaAlt => rune::WindowBackdrop::MicaAlt,
            Material::Acrylic => rune::WindowBackdrop::Acrylic,
        }
    }
}

/// Experimental glyph rasterizer override (kept in the Experimental tab; `Smooth` is default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextRender {
    /// Native DirectWrite hinted grayscale on Windows.
    DirectWrite,
    /// Native subpixel ClearType via DirectWrite on Windows.
    ClearType,
    /// Recommended default: Windfoil GPU smoothing with vertical hinting on Windows/Linux, CoreText on macOS.
    #[default]
    #[serde(other)]
    Smooth,
}

impl TextRender {
    pub const ALL: [TextRender; 3] = [TextRender::Smooth, TextRender::DirectWrite, TextRender::ClearType];

    /// Modes supported on the current OS (`DirectWrite` and `ClearType` are Windows-only).
    pub fn available() -> &'static [TextRender] {
        if cfg!(windows) { &Self::ALL } else { &[TextRender::Smooth] }
    }

    pub fn label(self) -> &'static str {
        match self {
            TextRender::Smooth => t!("settings.smooth_gpu"),
            TextRender::DirectWrite => "DirectWrite",
            TextRender::ClearType => "ClearType",
        }
    }

    pub fn smoothing(self) -> FontSmoothing {
        match self {
            TextRender::Smooth => FontSmoothing::default(),
            TextRender::DirectWrite if cfg!(windows) => FontSmoothing::DirectWrite,
            TextRender::DirectWrite => FontSmoothing::default(),
            TextRender::ClearType if cfg!(windows) => FontSmoothing::ClearType,
            TextRender::ClearType => FontSmoothing::default(),
        }
    }
}

/// How a notch of a mouse wheel moves a list, in every window. A touchpad's or a free-spinning
/// wheel's points move it at once whatever is chosen (Rune applies them directly).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WheelScroll {
    /// The glide the app had before this choice: a critically damped 0.24 s spring (Rune's
    /// `FastStart`), 7 % of a notch in the first 60 Hz frame and half of it in 64 ms.
    Smooth,
    /// No glide: each notch lands in the frame it comes.
    Off,
    /// [`FAST_WHEEL`]: a third of a notch in the first frame, as fast as RustyFiles' glide.
    /// (serde wants that variant last.)
    #[default]
    #[serde(other)]
    Fast,
}

/// An overdamped spring (ζ = 2.5) that follows the exponential ease-out RustyFiles gives a
/// notch on Windows (τ = 40 ms) to within a few points of a notch in every frame: 33 % of it in
/// the first 60 Hz frame, half in 28 ms, 95 % in 116 ms. A critically damped spring as quick at
/// the start stops short (95 % in about 68 ms); one with the same half time starts at 26 %.
pub const FAST_WHEEL: rune::Spring = rune::Spring::new(0.05, -0.6);

impl WheelScroll {
    pub const ALL: [WheelScroll; 3] = [WheelScroll::Fast, WheelScroll::Smooth, WheelScroll::Off];

    pub fn label(self) -> &'static str {
        match self {
            WheelScroll::Fast => t!("settings.wheel_fast"),
            WheelScroll::Smooth => t!("settings.wheel_smooth"),
            WheelScroll::Off => t!("settings.wheel_off"),
        }
    }

    /// Whether a notch glides at all.
    pub fn glides(self) -> bool {
        self != WheelScroll::Off
    }

    /// The spring a notch glides on (Off never uses it).
    pub fn spring(self) -> rune::Spring {
        match self {
            WheelScroll::Smooth => rune::WheelCurve::FAST_START_SPRING,
            WheelScroll::Fast | WheelScroll::Off => FAST_WHEEL,
        }
    }

    pub fn curve(self) -> rune::WheelCurve {
        rune::WheelCurve::Spring(self.spring())
    }

    /// Hands the choice to a window: its next notches follow it (Off also lands a glide under way;
    /// a glide under way keeps its spring until the next notch).
    pub fn apply(self, tx: &mut rune::Tx) {
        tx.set_wheel_glide(self.glides());
        tx.set_wheel_curve(self.curve());
    }
}

/// Transfers at once: at least one, at most this many.
pub const MAX_AT_ONCE: u8 = 10;

/// The interface's language: the system's (the first of its preferred languages the app has,
/// else English) or one picked in Options. Kept as `"Auto"` or the language's id (`"pt-BR"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Auto,
    /// A language the app has, by its id in `openexplorer_i18n::locales` ("en", "pt-BR").
    Locale(&'static str),
}

impl Language {
    /// Automatic, then every language the app has.
    pub fn all() -> impl Iterator<Item = Language> {
        std::iter::once(Language::Auto).chain(openexplorer_i18n::locales().iter().map(|l| Language::Locale(l.id())))
    }

    /// The language called `name` in settings.json: `"Auto"`, a language's id, or the names
    /// before there were more languages ("Portuguese", "English"). Automatic for one the app
    /// doesn't have (a newer version's).
    fn named(name: &str) -> Language {
        let id = match name {
            "Portuguese" => openexplorer_i18n::PORTUGUESE,
            "English" => openexplorer_i18n::ENGLISH,
            other => other,
        };
        openexplorer_i18n::locales().iter().find(|l| l.id() == id).map_or(Language::Auto, |l| Language::Locale(l.id()))
    }

    /// Its name in settings.json, and in the options' keys.
    pub fn name(self) -> &'static str {
        match self {
            Language::Auto => "Auto",
            Language::Locale(id) => id,
        }
    }

    /// Its name in the options, each language in its own words.
    pub fn label(self) -> &'static str {
        match self {
            Language::Auto => openexplorer_i18n::t!("common.automatic"),
            Language::Locale(id) => openexplorer_i18n::locales().iter().find(|l| l.id() == id).map_or(id, |l| l.label()),
        }
    }

    /// The id of the language it shows the interface in.
    pub fn id(self) -> &'static str {
        match self {
            Language::Auto => openexplorer_i18n::system_locale(),
            Language::Locale(id) => id,
        }
    }

    /// Makes it the interface's language from now on, Rune's own words and menus too.
    pub fn apply(self) {
        openexplorer_i18n::set_locale(self.id());
        let now = openexplorer_i18n::locale();
        rune::labels::set_locale(now.tag());
        rune::labels::set_direction(if now.rtl() { rune::Direction::Rtl } else { rune::Direction::Ltr });
    }
}

impl Serialize for Language {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map_or(Language::Auto, |name| Language::named(&name)))
    }
}

/// How many file panes are shown in the Explore view: 1 (single pane with tree on the left and
/// files on the right), 2 (side by side, default), or 4 (2×2 grid).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneLayout {
    One,
    Four,
    #[default]
    #[serde(other)]
    Two,
}

impl PaneLayout {
    pub const ALL: [PaneLayout; 3] = [PaneLayout::One, PaneLayout::Two, PaneLayout::Four];

    pub fn count(self) -> usize {
        match self {
            PaneLayout::One => 1,
            PaneLayout::Two => 2,
            PaneLayout::Four => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PaneLayout::One => t!("settings.one_pane"),
            PaneLayout::Two => t!("settings.two_panes"),
            PaneLayout::Four => t!("settings.four_panes"),
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            PaneLayout::One => &crate::icons::VIEW_ONE_PANE,
            PaneLayout::Two => &crate::icons::VIEW_TWO_PANES,
            PaneLayout::Four => &crate::icons::VIEW_FOUR_PANES,
        }
    }
}

fn yes() -> bool {
    true
}

/// External archive extractor used for local "Extract here" and "Extract to folder".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveExtractor {
    HatchZip,
    SevenZip,
    NanaZip,
    WinRar,
    PeaZip,
    Bandizip,
    System,
    Custom,
    /// Use the highest-priority detected extractor (HatchZip > 7-Zip > NanaZip > WinRAR > PeaZip > Bandizip > System).
    #[default]
    #[serde(other)]
    Auto,
}

impl ArchiveExtractor {
    pub const KNOWN_TOOLS: [ArchiveExtractor; 6] = [
        ArchiveExtractor::HatchZip,
        ArchiveExtractor::SevenZip,
        ArchiveExtractor::NanaZip,
        ArchiveExtractor::WinRar,
        ArchiveExtractor::PeaZip,
        ArchiveExtractor::Bandizip,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            ArchiveExtractor::Auto => "Auto",
            ArchiveExtractor::HatchZip => "HatchZip",
            ArchiveExtractor::SevenZip => "7-Zip",
            ArchiveExtractor::NanaZip => "NanaZip",
            ArchiveExtractor::WinRar => "WinRAR",
            ArchiveExtractor::PeaZip => "PeaZip",
            ArchiveExtractor::Bandizip => "Bandizip",
            ArchiveExtractor::System => t!("settings.extractor_system"),
            ArchiveExtractor::Custom => t!("settings.extractor_custom"),
        }
    }
}

/// Visual layout of file and folder context menus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextMenuStyle {
    /// Classic text rows with right-aligned shortcuts and grouped submenus.
    Classic,
    /// Top quick-action icon bar for Cut/Copy/Paste/Rename/Delete plus grouped submenus.
    /// Last so unknown values from newer versions fall back cleanly to `Compact`.
    #[default]
    #[serde(other)]
    Compact,
}

impl ContextMenuStyle {
    pub const ALL: [ContextMenuStyle; 2] = [ContextMenuStyle::Compact, ContextMenuStyle::Classic];
}

/// Modular visibility and layout configuration for right-click context menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextMenuConfig {
    pub style: ContextMenuStyle,
    /// Show the `New ›` submenu in empty-space context menus.
    pub show_new: bool,
    /// Also show `New ›` when right-clicking an item (off by default to keep item menus focused).
    pub show_new_on_items: bool,
    /// Show `Open in new tab` on folders.
    pub show_open_in_new_tab: bool,
    /// Show `Pin / Unpin to Quick Access`.
    pub show_pin: bool,
    /// Show `Duplicate`.
    pub show_duplicate: bool,
    /// Show `Copy path`.
    pub show_copy_path: bool,
    /// Show `Compare` (only when a valid comparison pair exists).
    pub show_compare: bool,
    /// Show `Extract ›` / `Compress to ZIP` on local items.
    pub show_archives: bool,
    /// Show `Open in Terminal` on local folders.
    pub show_terminal: bool,
    /// Show `Show in system file manager` on local items.
    pub show_reveal: bool,
    /// Show `Select all` / `Invert selection` in empty space.
    pub show_selection_tools: bool,
    /// Show `Refresh` in empty space.
    pub show_refresh: bool,
    /// Show `Sort by ›` in empty space.
    pub show_sort: bool,
    /// Show `Properties`.
    pub show_properties: bool,
}

impl Default for ContextMenuConfig {
    fn default() -> Self {
        Self {
            style: ContextMenuStyle::Compact,
            show_new: true,
            show_new_on_items: false,
            show_open_in_new_tab: true,
            show_pin: true,
            show_duplicate: true,
            show_copy_path: true,
            show_compare: true,
            show_archives: true,
            show_terminal: true,
            show_reveal: true,
            show_selection_tools: true,
            show_refresh: true,
            show_sort: true,
            show_properties: true,
        }
    }
}

impl ContextMenuConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    pub theme: Theme,
    pub font: TextFont,
    pub text_render: TextRender,
    /// Number of visible panes in Explore (1, 2, or 4).
    pub pane_layout: PaneLayout,
    /// Files sent to the cloud or server at the same time.
    pub uploads: u8,
    /// Files fetched from the cloud or server at the same time.
    pub downloads: u8,
    /// Fetch a big file (64 MB or more) in parallel pieces: measured on a 500 MiB file, 10.4 s
    /// in one stream against 5.8 s in eight. On by default; kept under a name of its own since
    /// it started off, so everyone's old `segmented_downloads: false`, left from before downloads
    /// existed, doesn't keep it off.
    #[serde(rename = "big_files_in_segments")]
    pub segmented_downloads: bool,
    /// Show hidden files and `.` dotfiles in local folders, servers and the navigation tree.
    pub show_hidden: bool,
    /// Show files' extensions ("report.pdf") in the panes' lists. On by default, and for a
    /// settings file from before the switch existed; off, a file shows as "report". Only the
    /// lists: the address bar, the tree, dialogs and the transfers keep the whole name.
    pub show_extensions: bool,
    /// Adaptive layout: each folder opens in the layout last given to it by hand, and one never
    /// given any in Grid when it holds mostly pictures and videos, Details otherwise. Off by
    /// default: a pane keeps one layout everywhere.
    pub adaptive_layout: bool,
    /// Allow inline tree expansion of folders in Details view. On by default.
    #[serde(default = "yes")]
    pub expandable_folders: bool,
    /// Allow opening folders in side-by-side Miller columns (`>` button, `Alt+→`, context menu). On by default.
    #[serde(default = "yes")]
    pub side_columns: bool,
    /// Remove finished transfers from the queue automatically once done. Off by default; kept
    /// under `auto_clear_completed` in JSON so older settings files with `clear_completed: true`
    /// adopt the new default instead of keeping finished rows hidden.
    #[serde(rename = "auto_clear_completed")]
    pub clear_completed: bool,
    /// Delete local files permanently (with confirmation) instead of sending them to Recycle Bin.
    pub skip_recycle_bin: bool,
    /// Where the main window was when it last closed, to open there again.
    pub window: Option<crate::window_place::Saved>,
    /// Last logical size `(width, height)` of the independent Rule Editor window (always centered on open).
    #[serde(default)]
    pub rule_editor_size: Option<(u32, u32)>,
    /// Experimental: a Windows 11 material (`material`) behind the window. Turning it on, off,
    /// or changing the material takes effect at once.
    pub mica: bool,
    pub material: Material,
    /// Experimental: a search's matches in names marked as with a highlighter, rather than
    /// only coloured.
    pub search_marker: bool,
    /// Download newer stable releases on the same major version in the background and install
    /// them on the next start (or when clicking "Restart to update").
    pub auto_update: bool,
    /// Master switch for native UI animations (all enabled by default).
    pub animations: bool,
    /// Fluid gliding hover highlight across rows, folders and controls.
    pub animate_hover: bool,
    /// Wiggle icons of files/folders picked up with Ctrl+C / Ctrl+X.
    pub animate_clipboard: bool,
    /// Smoothly animate list row/icon zoom on Ctrl+scroll and pinch gestures.
    pub animate_zoom: bool,
    /// Smooth selection highlights, keyboard glide, sort reorder and tree chevron rotation.
    pub animate_selection: bool,
    /// Subtle alternating row stripes (zebra stripes) in the file list.
    pub zebra_stripes: bool,
    /// How a mouse wheel's notch moves a list.
    pub wheel_scroll: WheelScroll,
    /// Experimental (Windows): the window's content keeps up with a drag of its left or top
    /// edge (Rune's `ResizeSync::On`), from the next start.
    pub resize_sync: bool,
    /// Experimental (macOS, Linux): the window's background and its folder trees show the
    /// system's sidebar material (macOS) or blur (Wayland), from the next start. Windows has its
    /// Acrylic through `mica` and `material`.
    pub acrylic: bool,
    /// Experimental: the main window as a file manager's, the panes' tabs in the title bar and
    /// Contas, Sincronizar and Agendar in its ⋯ menu, in place of the row of those buttons.
    pub explorer_mode: bool,
    /// Opções › Geral › Abrir com o sistema, as last chosen: the system opens the app at login,
    /// with `--autostart`. The switch shows what the system itself says ([`login_shown`]).
    pub open_at_login: bool,
    /// Opened by the system at login, the app starts hidden in the tray (Windows only).
    pub start_in_tray: bool,
    /// Closing the main window leaves the app in the tray (Windows only; see
    /// `tray::close_to_tray`).
    pub close_to_tray: bool,
    /// Show desktop notifications when long transfers, folder syncs, or scheduled tasks finish or fail.
    #[serde(default = "yes")]
    pub system_notifications: bool,
    /// Preferred archive extractor for local files (`Auto` picks detected HatchZip/7-Zip/.../System).
    pub archive_extractor: ArchiveExtractor,
    /// Custom archive extractor executable path when `archive_extractor == ArchiveExtractor::Custom`.
    pub custom_extractor_path: String,
    /// Custom archive extractor arguments for "Extract here" (`{archive}`, `{dest}`).
    pub custom_extractor_here_args: String,
    /// Custom archive extractor arguments for "Extract to folder" (`{archive}`, `{dest}`).
    pub custom_extractor_folder_args: String,
    /// Modular layout and visible items for right-click context menus.
    pub context_menu: ContextMenuConfig,
    /// Left navigation sidebar section order, visibility, collapse state, and space-bar options.
    pub sidebar: crate::sidebar::SidebarConfig,
}

impl Settings {
    /// Whether the window opens with the acrylic background: asked for, off Windows (there the
    /// translucent background's Acrylic effect is it).
    pub fn acrylic_window(&self) -> bool {
        self.acrylic && !cfg!(windows)
    }
}

#[cfg(test)]
#[test]
fn the_acrylic_background_only_off_windows() {
    assert_eq!(Settings { acrylic: true, ..Settings::default() }.acrylic_window(), !cfg!(windows));
    assert!(!Settings::default().acrylic_window());
}

impl Default for Settings {
    fn default() -> Settings {
        // Four uploads at once: measured, one file tops out near 35 MB/s per connection to
        // Google, four together reached 55 MB/s.
        Settings {
            language: Language::Auto,
            theme: Theme::Auto,
            font: TextFont::System,
            text_render: TextRender::Smooth,
            pane_layout: PaneLayout::Two,
            uploads: 4,
            downloads: 4,
            segmented_downloads: true,
            show_hidden: false,
            show_extensions: true,
            adaptive_layout: false,
            expandable_folders: true,
            side_columns: true,
            clear_completed: false,
            skip_recycle_bin: false,
            window: None,
            rule_editor_size: None,
            mica: false,
            material: Material::Mica,
            search_marker: false,
            auto_update: true,
            animations: true,
            animate_hover: true,
            animate_clipboard: true,
            animate_zoom: true,
            animate_selection: true,
            zebra_stripes: true,
            wheel_scroll: WheelScroll::Fast,
            resize_sync: false,
            acrylic: false,
            explorer_mode: false,
            open_at_login: false,
            start_in_tray: false,
            close_to_tray: false,
            system_notifications: true,
            archive_extractor: ArchiveExtractor::Auto,
            custom_extractor_path: String::new(),
            custom_extractor_here_args: String::new(),
            custom_extractor_folder_args: String::new(),
            context_menu: ContextMenuConfig::default(),
            sidebar: crate::sidebar::SidebarConfig::default(),
        }
    }
}

/// The login item: this program, opened with `--autostart` (macOS opens the app without it).
fn login_item() -> rune::LoginItemOptions {
    rune::LoginItemOptions::new().arg(crate::AUTOSTART)
}

/// Asks the system, off the window's thread, whether it opens the app at login.
pub fn read_login_item(s: &crate::State) {
    if cfg!(test) || rune::is_headless() || crate::in_scene() {
        return;
    }
    crate::background(s, |emit| emit(crate::Msg::LoginItem { status: rune::login_item::status_with(&login_item()), error: None }));
}

/// Abrir com o sistema turned `on` or off: the choice kept, and the system asked off the window's
/// thread to open the app at login or not. The switch moves at once; the answer corrects it.
pub fn set_open_at_login(s: &mut crate::State, on: bool) {
    s.settings.open_at_login = on;
    if !crate::in_scene() {
        s.settings.save();
    }
    s.login_item = Some(if on { rune::LoginItemStatus::Enabled } else { rune::LoginItemStatus::Disabled });
    s.login_item_error = false;
    // A scene opened in a window shows the switch move, and registers nothing.
    if cfg!(test) || rune::is_headless() || crate::in_scene() {
        return;
    }
    crate::background(s, move |emit| {
        let options = login_item();
        let (status, error) = match rune::login_item::set_enabled_with(on, &options) {
            Ok(status) => (status, None),
            Err(e) => (rune::login_item::status_with(&options), Some(e.to_string())),
        };
        emit(crate::Msg::LoginItem { status, error });
    });
}

/// Whether Abrir com o sistema shows on: as the system says, when it says; else as last chosen.
pub fn login_shown(s: &crate::State) -> bool {
    use rune::LoginItemStatus::{Disabled, Enabled, RequiresApproval};
    match s.login_item {
        Some(status @ (Enabled | Disabled | RequiresApproval)) => status == Enabled,
        _ => s.settings.open_at_login,
    }
}

/// A count of transfers at once kept between 1 and [`MAX_AT_ONCE`].
pub fn at_once(n: i32) -> u8 {
    n.clamp(1, MAX_AT_ONCE as i32) as u8
}

fn file() -> std::path::PathBuf {
    openexplorer_gdrive::config_dir().join("settings.json")
}

impl Theme {
    /// The window's own light or dark (its title bar, and Mica's tint) for this theme.
    pub fn color_scheme(self) -> rune::ColorScheme {
        match self {
            Theme::Auto => rune::ColorScheme::System,
            Theme::Light => rune::ColorScheme::Light,
            Theme::Dark => rune::ColorScheme::Dark,
        }
    }
}

impl Settings {
    /// The settings saved; in tests, the defaults, whatever whoever runs them chose.
    pub fn load() -> Settings {
        if cfg!(test) {
            return Settings::default();
        }
        let s: Settings = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Settings { uploads: at_once(s.uploads.into()), downloads: at_once(s.downloads.into()), ..s }
    }

    pub fn save(&self) {
        // Tests change settings as the dialog does; the settings of whoever runs them stay.
        if cfg!(test) {
            return;
        }
        let Ok(text) = serde_json::to_vec_pretty(self) else { return };
        let _ = std::fs::create_dir_all(openexplorer_gdrive::config_dir());
        let _ = std::fs::write(file(), text);
    }

    #[inline]
    pub fn hover_animated(&self) -> bool {
        self.animations && self.animate_hover
    }

    #[inline]
    pub fn clipboard_animated(&self) -> bool {
        self.animations && self.animate_clipboard
    }

    #[inline]
    pub fn zoom_animated(&self) -> bool {
        self.animations && self.animate_zoom
    }

    #[inline]
    pub fn selection_animated(&self) -> bool {
        self.animations && self.animate_selection
    }
}

/// Sidebar sections in the Opções dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptionsTab {
    #[default]
    General,
    ContextMenu,
    Animations,
    Transfers,
    Cache,
    Plugins,
    Logs,
    Experimental,
}

impl OptionsTab {
    pub const ALL: [OptionsTab; 8] = [
        OptionsTab::General,
        OptionsTab::ContextMenu,
        OptionsTab::Animations,
        OptionsTab::Transfers,
        OptionsTab::Cache,
        OptionsTab::Plugins,
        OptionsTab::Logs,
        OptionsTab::Experimental,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OptionsTab::General => t!("common.general"),
            OptionsTab::ContextMenu => t!("settings.context_menu"),
            OptionsTab::Animations => t!("common.animations"),
            OptionsTab::Transfers => t!("common.transfers"),
            OptionsTab::Cache => "Cache",
            OptionsTab::Plugins => t!("plugins.tab_label"),
            OptionsTab::Logs => "Logs",
            OptionsTab::Experimental => "Experimental",
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            OptionsTab::General => &crate::icons::SETTINGS,
            OptionsTab::ContextMenu => &crate::icons::M_SLIDERS,
            OptionsTab::Animations => &crate::icons::OPT_ANIMATIONS,
            OptionsTab::Transfers => &crate::icons::OPT_TRANSFERS,
            OptionsTab::Cache => &crate::icons::OPT_CACHE,
            OptionsTab::Plugins => &crate::icons::M_PLUGIN,
            OptionsTab::Logs => &crate::icons::OPT_LOGS,
            OptionsTab::Experimental => &crate::icons::OPT_EXPERIMENTAL,
        }
    }
}

/// Ephemeral UI state of the open Opções dialog.
pub struct OptionsView {
    pub tab: OptionsTab,
    pub log_filter: TextEdit,
    pub log_lines: Vec<String>,
    pub log_bytes: u64,
    /// Styled ANSI log buffer rendered by `rune_kit::LogView` on Options › Logs.
    pub log_ansi: rune_kit::AnsiLog,
    pub log_line_numbers: bool,
    pub log_wrap: bool,
    pub log_match_idx: usize,
    pub log_copy: rune_kit::CopyButtonState,
    /// The Cache page: what the caches take, and clearing them.
    pub cache: crate::caches::Page,
    /// The Plugins page: active subtab, catalog search/filter, removal prompt.
    pub plugins: crate::plugin_catalog::Page,
    /// The text of Transferências' Uploads simultâneos and Downloads simultâneos, as typed.
    pub uploads: TextEdit,
    pub downloads: TextEdit,
    /// The menu open over the page, by the key of the field it hangs from.
    pub menu: Option<&'static str>,
    /// What Pesquisar opções has: the sections listed are those it finds.
    pub search: TextEdit,
    /// The language list is open.
    pub language_open: bool,
    /// The page opens scrolled to its end: a scene's, to show its last group.
    pub at_end: bool,
    /// External archive extractors detected on disk when Options opened (never refreshed in `view()`).
    pub detected_extractors: Vec<crate::archive::DetectedExtractor>,
    /// Custom extractor executable path field.
    pub custom_extractor_path: TextEdit,
    /// Custom extractor "Extract here" arguments field.
    pub custom_extractor_here_args: TextEdit,
    /// Custom extractor "Extract to folder" arguments field.
    pub custom_extractor_folder_args: TextEdit,
}

pub const MAX_LOG_LINES: usize = 300;

impl OptionsView {
    pub fn open(tab: OptionsTab, settings: &Settings) -> OptionsView {
        let (log_lines, log_bytes) = openexplorer_gdrive::read_log(MAX_LOG_LINES);
        let mut view = OptionsView {
            tab,
            log_filter: TextEdit::new(""),
            log_lines,
            log_bytes,
            log_ansi: rune_kit::AnsiLog::new().overwrite_cr(false),
            log_line_numbers: true,
            log_wrap: true,
            log_match_idx: 0,
            log_copy: rune_kit::CopyButtonState::new(),
            cache: Default::default(),
            plugins: Default::default(),
            uploads: TextEdit::default(),
            downloads: TextEdit::default(),
            menu: None,
            search: TextEdit::default(),
            language_open: false,
            at_end: false,
            detected_extractors: crate::archive::detect_extractors(),
            custom_extractor_path: TextEdit::default(),
            custom_extractor_here_args: TextEdit::default(),
            custom_extractor_folder_args: TextEdit::default(),
        };
        view.rebuild_log_ansi();
        view.show_counts(settings);
        view
    }

    /// The transfers at once and custom extractor fields in `settings`, as when Restaurar padrões puts
    /// them back.
    pub fn show_counts(&mut self, settings: &Settings) {
        self.uploads = TextEdit::new(settings.uploads.to_string());
        self.downloads = TextEdit::new(settings.downloads.to_string());
        self.custom_extractor_path = TextEdit::new(settings.custom_extractor_path.clone());
        self.custom_extractor_here_args = TextEdit::new(settings.custom_extractor_here_args.clone());
        self.custom_extractor_folder_args = TextEdit::new(settings.custom_extractor_folder_args.clone());
    }

    pub fn refresh_logs(&mut self) {
        let (lines, bytes) = openexplorer_gdrive::read_log(MAX_LOG_LINES);
        self.set_logs(lines, bytes);
    }

    /// Replaces the displayed log entries and rebuilds the styled [`rune_kit::AnsiLog`] buffer.
    pub fn set_logs(&mut self, lines: Vec<String>, bytes: u64) {
        self.log_lines = lines;
        self.log_bytes = bytes;
        self.log_match_idx = 0;
        self.rebuild_log_ansi();
    }

    /// Formats `self.log_lines` into `self.log_ansi` with subtle ANSI SGR level/timestamp styling.
    /// Untrusted log bytes are stripped of control sequences (including `ESC` and bare `\r`) so
    /// filenames, server messages, and plugin logs cannot erase, hide, swallow, or spoof entries.
    pub fn rebuild_log_ansi(&mut self) {
        self.log_ansi.clear();
        self.log_ansi.set_overwrite_cr(false);
        for line in &self.log_lines {
            let (stamp, rest) = match line.split_once(' ') {
                Some((ts, msg)) if ts.contains(':') => (ts, msg),
                _ => ("", line.as_str()),
            };
            let stamp = strip_log_controls(stamp);
            let rest = strip_log_controls(rest);
            if !stamp.is_empty() {
                self.log_ansi.push("\x1b[2m");
                self.log_ansi.push(&stamp);
                self.log_ansi.push("\x1b[0m ");
            }
            let lower = rest.to_lowercase();
            let is_rate_limit = lower.contains("http 429");
            let is_err = lower.contains("erro")
                || lower.contains("falha")
                || lower.contains("pânico")
                || lower.contains("error")
                || lower.contains("failed")
                || lower.contains("panic")
                || (lower.contains("http 4") && !is_rate_limit)
                || lower.contains("http 5");
            let is_warn = is_rate_limit
                || lower.contains("aviso")
                || lower.contains("warn")
                || lower.contains("retry")
                || lower.contains("tentativa");
            let is_ok = !lower.contains("desconectad")
                && !lower.contains("disconnect")
                && (lower.contains("conectada")
                    || lower.contains("conectado")
                    || lower.contains("concluíd")
                    || lower.contains("enviado")
                    || lower.contains("salvo")
                    || lower.contains("limpo")
                    || has_ascii_word(&lower, "ok"));
            if is_err {
                self.log_ansi.push("\x1b[1;31m");
                self.log_ansi.push(&rest);
                self.log_ansi.push("\x1b[0m");
            } else if is_warn {
                self.log_ansi.push("\x1b[33m");
                self.log_ansi.push(&rest);
                self.log_ansi.push("\x1b[0m");
            } else if is_ok {
                self.log_ansi.push("\x1b[32m");
                self.log_ansi.push(&rest);
                self.log_ansi.push("\x1b[0m");
            } else if let Some((prefix, tail)) = rest.split_once(": ")
                && prefix.chars().count() <= 24
            {
                self.log_ansi.push("\x1b[36m");
                self.log_ansi.push(prefix);
                self.log_ansi.push(":\x1b[0m ");
                self.log_ansi.push(tail);
            } else {
                self.log_ansi.push(&rest);
            }
            self.log_ansi.push("\n");
        }
        self.log_ansi.finish();
    }

    #[cfg(test)]
    pub fn filtered_logs(&self) -> Vec<&str> {
        let q = self.log_filter.text.trim().to_lowercase();
        if q.is_empty() {
            return self.log_lines.iter().map(String::as_str).collect();
        }
        let words: Vec<&str> = q.split_whitespace().collect();
        self.log_lines
            .iter()
            .map(String::as_str)
            .filter(|line| {
                let lower = line.to_lowercase();
                words.iter().all(|w| lower.contains(w))
            })
            .collect()
    }
}

fn strip_log_controls(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.bytes().any(|b| b == b'\x1b' || b == b'\x7f' || (b < 0x20 && b != b'\t')) {
        return std::borrow::Cow::Borrowed(s);
    }
    let out: String = s
        .chars()
        .filter(|&c| c == '\t' || (c != '\x1b' && c != '\x7f' && (c as u32) >= 0x20))
        .collect();
    std::borrow::Cow::Owned(out)
}

fn has_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(word) {
        let start = from + rel;
        let end = start + word.len();
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The language is kept by its id; the names from before more languages read as theirs,
    /// and one this build lacks (a newer version's) as Automatic.
    #[test]
    fn the_language_reads_back() {
        let read = |json: &str| serde_json::from_str::<Settings>(json).unwrap().language;
        assert_eq!(read(r#"{"language": "Portuguese"}"#), Language::Locale("pt-BR"));
        assert_eq!(read(r#"{"language": "English"}"#), Language::Locale("en"));
        assert_eq!(read(r#"{"language": "pt-BR"}"#), Language::Locale("pt-BR"));
        assert_eq!((read(r#"{"language": "xx"}"#), read(r#"{"language": null}"#), read("{}")), (Language::Auto, Language::Auto, Language::Auto));
        let saved = serde_json::to_string(&Settings { language: Language::Locale("pt-BR"), ..Settings::default() }).unwrap();
        assert!(saved.contains(r#""language":"pt-BR""#), "{saved}");
        assert_eq!(Language::all().map(Language::name).collect::<Vec<_>>(), ["Auto", "en", "pt-BR"]);
        assert_eq!((Language::Locale("en").label(), Language::Locale("pt-BR").label()), ("English", "Português"));
    }

    /// Settings saved before the choice of material read as Mica, and a material this build
    /// doesn't know reads as Mica too, without losing the rest of the file.
    #[test]
    fn the_material_defaults_to_mica() {
        let old: Settings = serde_json::from_str(r#"{"theme": "Dark", "mica": true}"#).unwrap();
        assert_eq!((old.theme, old.mica, old.material), (Theme::Dark, true, Material::Mica));
        let later: Settings = serde_json::from_str(r#"{"theme": "Dark", "mica": true, "material": "Tabbed"}"#).unwrap();
        assert_eq!((later.theme, later.mica, later.material), (Theme::Dark, true, Material::Mica));
        let back: Settings = serde_json::from_str(&serde_json::to_string(&Settings { material: Material::Acrylic, ..Settings::default() }).unwrap()).unwrap();
        assert_eq!(back.material, Material::Acrylic);
    }

    /// The wheel's choice comes back as saved; a file from before it, or with a choice this
    /// version doesn't know, reads as the fast glide without losing the rest.
    #[test]
    fn the_wheel_choice_is_saved_and_read_back() {
        assert_eq!(Settings::default().wheel_scroll, WheelScroll::Fast);
        for w in WheelScroll::ALL {
            let back: Settings = serde_json::from_str(&serde_json::to_string(&Settings { wheel_scroll: w, ..Settings::default() }).unwrap()).unwrap();
            assert_eq!(back.wheel_scroll, w);
        }
        let old: Settings = serde_json::from_str(r#"{"theme": "Dark"}"#).unwrap();
        assert_eq!((old.theme, old.wheel_scroll), (Theme::Dark, WheelScroll::Fast));
        let later: Settings = serde_json::from_str(r#"{"theme": "Dark", "wheel_scroll": "Bouncy"}"#).unwrap();
        assert_eq!((later.theme, later.wheel_scroll), (Theme::Dark, WheelScroll::Fast));
    }

    #[test]
    fn settings_read_back_and_stay_in_bounds() {
        assert!(!Settings::default().clear_completed);
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap(), Settings::default());
        // An older settings file with `clear_completed: true` adopts the new `false` default.
        let legacy: Settings = serde_json::from_str(r#"{"theme":"Dark","uploads":7,"show_hidden":true,"clear_completed":true}"#).unwrap();
        assert_eq!((legacy.theme, legacy.uploads, legacy.downloads, legacy.show_hidden, legacy.clear_completed, legacy.skip_recycle_bin), (Theme::Dark, 7, 4, true, false, false));
        // Extensions show for a file from before their switch.
        assert!(legacy.show_extensions);
        // Adaptive layout stays off until turned on.
        assert!(!legacy.adaptive_layout);
        // Enabling auto-clear under the current key persists across save/load round-trips.
        let auto_clear: Settings = serde_json::from_str(r#"{"auto_clear_completed":true}"#).unwrap();
        assert!(auto_clear.clear_completed);
        let round_trip: Settings = serde_json::from_str(&serde_json::to_string(&auto_clear).unwrap()).unwrap();
        assert!(round_trip.clear_completed);
        let s: Settings = serde_json::from_str(r#"{"theme":"HighContrast","uploads":7}"#).unwrap();
        assert_eq!((s.theme, s.uploads), (Theme::Auto, 7));
        assert_eq!((at_once(0), at_once(50), at_once(3)), (1, MAX_AT_ONCE, 3));
        assert!(Theme::Auto.dark(true) && !Theme::Light.dark(true) && Theme::Dark.dark(false));
        assert_eq!(Settings::default().font, TextFont::System);
        assert_eq!(Settings::default().text_render, TextRender::Smooth);
        // Big files come in segments, even for settings that kept the old switch off.
        let s: Settings = serde_json::from_str(r#"{"segmented_downloads":false}"#).unwrap();
        assert!(s.segmented_downloads);
        let off: Settings = serde_json::from_str(r#"{"big_files_in_segments":false}"#).unwrap();
        assert!(!off.segmented_downloads);
        // Animations default to enabled even when reading an older settings file.
        assert!(s.hover_animated() && s.clipboard_animated() && s.zoom_animated() && s.selection_animated());
        let muted = Settings { animations: false, ..Settings::default() };
        assert!(!muted.hover_animated() && !muted.clipboard_animated() && !muted.zoom_animated() && !muted.selection_animated());
        assert_eq!(Settings::default().pane_layout, PaneLayout::Two);
        let one: Settings = serde_json::from_str(r#"{"pane_layout":"One"}"#).unwrap();
        assert_eq!((one.pane_layout, one.pane_layout.count()), (PaneLayout::One, 1));
        let four: Settings = serde_json::from_str(r#"{"pane_layout":"Four"}"#).unwrap();
        assert_eq!((four.pane_layout, four.pane_layout.count()), (PaneLayout::Four, 4));
        let unknown: Settings = serde_json::from_str(r#"{"pane_layout":"Six"}"#).unwrap();
        assert_eq!(unknown.pane_layout, PaneLayout::Two);
        assert!(Settings::default().system_notifications);
        assert!(serde_json::from_str::<Settings>("{}").unwrap().system_notifications);
        assert!(!serde_json::from_str::<Settings>(r#"{"system_notifications":false}"#).unwrap().system_notifications);
    }

    #[test]
    fn log_filter_matches_all_words_case_insensitively() {
        let mut view = OptionsView {
            tab: OptionsTab::Logs,
            log_filter: TextEdit::new("erro sftp"),
            log_lines: vec![
                "10:00:01.000 conectado: voce@gmail.com".into(),
                "10:01:02.500 Erro ao conectar SFTP nas.local".into(),
                "10:02:00.000 upload concluído".into(),
            ],
            log_bytes: 120,
            log_ansi: rune_kit::AnsiLog::new().overwrite_cr(false),
            log_line_numbers: true,
            log_wrap: true,
            log_match_idx: 0,
            log_copy: rune_kit::CopyButtonState::new(),
            cache: Default::default(),
            plugins: Default::default(),
            uploads: TextEdit::default(),
            downloads: TextEdit::default(),
            menu: None,
            search: TextEdit::default(),
            language_open: false,
            at_end: false,
            detected_extractors: Vec::new(),
            custom_extractor_path: TextEdit::default(),
            custom_extractor_here_args: TextEdit::default(),
            custom_extractor_folder_args: TextEdit::default(),
        };
        assert_eq!(view.filtered_logs(), ["10:01:02.500 Erro ao conectar SFTP nas.local"]);
        view.log_filter = TextEdit::new("");
        assert_eq!(view.filtered_logs().len(), 3);
    }

    #[test]
    fn archive_extractor_settings_round_trip_and_unknown_fallback() {
        let unknown: Settings = serde_json::from_str(r#"{"archive_extractor":"FutureTool"}"#).unwrap();
        assert_eq!(unknown.archive_extractor, ArchiveExtractor::Auto);

        let custom = Settings {
            archive_extractor: ArchiveExtractor::Custom,
            custom_extractor_path: r"C:\Tools\myzip.exe".into(),
            custom_extractor_here_args: "x {archive} -o {dest}".into(),
            custom_extractor_folder_args: "xf {archive} -o {dest}".into(),
            ..Settings::default()
        };
        let encoded = serde_json::to_string(&custom).unwrap();
        let decoded: Settings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.archive_extractor, ArchiveExtractor::Custom);
        assert_eq!(decoded.custom_extractor_path, r"C:\Tools\myzip.exe");
        assert_eq!(decoded.custom_extractor_here_args, "x {archive} -o {dest}");
        assert_eq!(decoded.custom_extractor_folder_args, "xf {archive} -o {dest}");
    }

    #[test]
    fn context_menu_config_round_trip_and_unknown_style_fallback() {
        let defaults: Settings = serde_json::from_str("{}").unwrap();
        let cm = defaults.context_menu;
        assert_eq!(cm.style, ContextMenuStyle::Compact);
        assert!(cm.is_default());
        assert!(cm.show_new);
        assert!(!cm.show_new_on_items);
        assert!(cm.show_open_in_new_tab);
        assert!(cm.show_pin);
        assert!(cm.show_duplicate);
        assert!(cm.show_copy_path);
        assert!(cm.show_compare);
        assert!(cm.show_archives);
        assert!(cm.show_terminal);
        assert!(cm.show_reveal);
        assert!(cm.show_selection_tools);
        assert!(cm.show_refresh);
        assert!(cm.show_sort);
        assert!(cm.show_properties);

        let unknown: Settings = serde_json::from_str(r#"{"context_menu":{"style":"Future","show_pin":false}}"#).unwrap();
        assert_eq!(unknown.context_menu.style, ContextMenuStyle::Compact);
        assert!(!unknown.context_menu.show_pin);
        assert!(!unknown.context_menu.show_new_on_items);
        assert!(unknown.context_menu.show_new);
        assert!(!unknown.context_menu.is_default());

        let custom = Settings {
            context_menu: ContextMenuConfig {
                style: ContextMenuStyle::Classic,
                show_new: false,
                show_new_on_items: true,
                show_duplicate: false,
                show_terminal: false,
                show_properties: false,
                ..ContextMenuConfig::default()
            },
            ..Settings::default()
        };
        assert!(!custom.context_menu.is_default());
        let encoded = serde_json::to_string(&custom).unwrap();
        let decoded: Settings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.context_menu, custom.context_menu);
    }
}
