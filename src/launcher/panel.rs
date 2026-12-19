//! The Apps tab: a grid of apps and folders to launch, drag to sort or
//! group, a search field, an Add tile, and the list of apps Windows knows.

use std::path::PathBuf;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};

use super::{LauncherApp, News, all_apps, choose, choose_folder, installed_target};
use crate::config::{Rgba, data_dir};
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::kept;
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::search::usage::{Usage, key_for_launcher};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEADER_H: f32 = 34.0;
const SEARCH_H: f32 = 30.0;
const HINT_H: f32 = 22.0;
const GAP: f32 = 8.0;
const RADIUS: f32 = 14.0;
const LABEL_H: f32 = 16.0;
const BUTTON_H: f32 = 26.0;
const WHEEL_STEP: f32 = 44.0;
const MAX_APPS: usize = 256;
/// Narrowest an automatically laid-out tile may get before a column is dropped.
const AUTO_MIN_W: f32 = 58.0;
/// Shortest a tile may be before the grid scrolls instead of filling the panel.
const MIN_TILE_H: f32 = 62.0;
const AUTO_MAX_COLS: usize = 12;
const CUSTOM_MAX_COLS: usize = 12;
/// Fewest columns the open island aims for when there are enough apps.
const ADAPTIVE_MIN_COLS: usize = 10;
const TILE_ALPHA: u8 = 0x12;
/// Pointer travel (DIP) that turns a press on a tile into a drag.
const DRAG_START: f32 = 6.0;
/// The outer part of a tile that reorders; the middle groups apps.
const EDGE: f32 = 0.28;
const FOLDER_NAME_MOST: usize = 32;

const GLYPH_ADD: char = '\u{E710}';
const GLYPH_APPS: char = '\u{E71D}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_EDIT: char = '\u{E70F}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_FOLDER: char = '\u{E8B7}';
const GLYPH_DESKTOP: char = '\u{E7F4}';

#[derive(Clone, Debug, PartialEq)]
pub enum LauncherAction {
    /// Pick a program or shortcut in Windows' dialog.
    Add,
    /// Pick a folder and add every shortcut in it.
    AddFolder,
    /// Show or hide the desktop icons.
    ToggleDesktopIcons,
    /// Show the apps Windows lists.
    AllApps,
    /// Back to the added apps, or out of a folder.
    Back,
    /// Start the app at this place in the list.
    Open(usize),
    /// Remove the app, or take it out of the folder it is shown in.
    Remove(usize),
    /// Add the installed app at this place in Windows' list.
    Pick(usize),
    /// Show a folder's apps.
    OpenFolder(String),
    /// Show a folder and start renaming it.
    RenameFolder(String),
    /// Start renaming the folder shown.
    Rename,
    /// Type into the search field.
    Search,
}

/// A tile in the grid: a loose app, a folder, or the Add tile.
#[derive(Clone, Debug, PartialEq)]
enum TileRef {
    App(usize),
    Folder(String),
    Add,
}

#[derive(Clone)]
struct TileHit {
    rect: RectF,
    tile: TileRef,
}

/// What is being dragged.
#[derive(Clone, Debug, PartialEq)]
enum DragItem {
    App(usize),
    Folder(String),
}

struct Drag {
    item: DragItem,
    start: (f32, f32),
    at: (f32, f32),
    moved: bool,
}

/// What letting go over a tile does.
#[derive(Clone, Debug, PartialEq)]
enum Drop {
    None,
    /// Put the dragged app and this one into a new folder.
    Group(usize),
    /// Put the dragged app into this folder.
    IntoFolder(String),
    /// Move the dragged app or folder before or after a tile.
    Reorder { target: TileRef, before: bool },
}

pub struct LauncherPanel {
    apps: Vec<LauncherApp>,
    file: Option<PathBuf>,
    /// Windows' own list, once read.
    all: Vec<(String, String)>,
    loading: bool,
    show_all: bool,
    /// The folder open, by name.
    folder_view: Option<String>,
    /// The folder name being typed.
    editing: Option<Field>,
    search: Field,
    /// Where an app picked in the dialog goes (Some(None): the main grid).
    pending_folder: Option<Option<String>>,
    scroll: f32,
    body: RectF,
    over_body: bool,
    /// Where the tiles were drawn, for presses and drops.
    tiles: Vec<TileHit>,
    drag: Option<Drag>,
    /// The tile chosen by the arrow keys (index among actionable tiles).
    selected: usize,
    /// Icons per row from config; None fits the panel width.
    columns_pref: Option<usize>,
    /// Columns and tile height used by the last draw, for keyboard moves.
    grid_cols: usize,
    grid_tile_h: f32,
    desktop_hidden: bool,
    /// What the user starts often, to rank search matches higher.
    usage: Usage,
}

#[derive(Clone, Copy)]
struct GridMetrics {
    cols: usize,
    w: f32,
    h: f32,
}

fn columns_from_config(raw: &str) -> Option<usize> {
    raw.trim().parse::<usize>().ok().filter(|n| (3..=CUSTOM_MAX_COLS).contains(n))
}

impl LauncherPanel {
    /// Grows the open island so the grid can show more columns and rows as
    /// apps are added, keeping tiles near their comfortable minimum size.
    fn adaptive_expanded(&self, cfg: &crate::config::Config, max_w: f32, max_h: f32) -> Option<(f32, f32)> {
        if self.show_all {
            return None;
        }
        let items = if let Some(name) = &self.folder_view {
            self.apps.iter().filter(|a| a.folder.as_deref() == Some(name.as_str())).count()
        } else {
            self.tile_refs().len()
        };
        let n = items + 1;
        if n <= 1 {
            return None;
        }
        let base_w = cfg.island.expanded_w.max(crate::layout::OPEN_WIDTH_MIN);
        let base_h = cfg.island.expanded_h;
        let cols = match self.columns_pref {
            Some(c) => c.clamp(1, CUSTOM_MAX_COLS),
            None => n.div_ceil(2).max(ADAPTIVE_MIN_COLS),
        }
        .min(n)
        .clamp(1, CUSTOM_MAX_COLS);
        let rows = n.div_ceil(cols);
        let shoulder = crate::layout::shoulder_dip(&cfg.island, crate::layout::SizeClass::Expanded) * 2.0;
        let chrome_w = 2.0 * crate::ui::tabs::PANEL_INSET + shoulder;
        let chrome_h = crate::ui::tabs::TAB_ROW_HEIGHT + 6.0 + crate::ui::tabs::PANEL_INSET + HEADER_H + SEARCH_H;
        let want_w = chrome_w + cols as f32 * AUTO_MIN_W + cols.saturating_sub(1) as f32 * GAP;
        let want_h = chrome_h + rows as f32 * MIN_TILE_H + rows.saturating_sub(1) as f32 * GAP;
        let w = want_w.clamp(base_w, max_w.max(base_w));
        let h = want_h.clamp(base_h, max_h.max(base_h));
        Some((w, h))
    }
}

impl Default for LauncherPanel {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            file: None,
            all: Vec::new(),
            loading: false,
            show_all: false,
            folder_view: None,
            editing: None,
            search: Field::default(),
            pending_folder: None,
            scroll: 0.0,
            body: RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
            over_body: false,
            tiles: Vec::new(),
            drag: None,
            selected: 0,
            columns_pref: None,
            grid_cols: AUTO_MAX_COLS,
            grid_tile_h: MIN_TILE_H,
            desktop_hidden: false,
            usage: Usage::default(),
        }
    }
}

impl LauncherPanel {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(&mut self, file: PathBuf) {
        let apps: Vec<LauncherApp> = kept::load(&file);
        self.apps = apps.into_iter().filter(|a| opens(&a.target)).take(MAX_APPS).collect();
        self.normalize();
        self.file = Some(file);
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        if let Err(e) = kept::save(file, &self.apps) {
            log::debug(&format!("keeping the apps failed: {e}"));
        }
    }

    /// Dissolves folders with fewer than two apps, and keeps each folder's
    /// apps together where the folder first stands.
    fn normalize(&mut self) {
        for i in 0..self.apps.len() {
            let Some(name) = self.apps[i].folder.clone() else { continue };
            let n = self.apps.iter().filter(|a| a.folder.as_deref() == Some(name.as_str())).count();
            if n < 2 {
                self.apps[i].folder = None;
            }
        }
        let mut out: Vec<LauncherApp> = Vec::with_capacity(self.apps.len());
        let mut done: Vec<String> = Vec::new();
        for i in 0..self.apps.len() {
            if let Some(name) = self.apps[i].folder.clone() {
                if done.contains(&name) {
                    continue;
                }
                done.push(name.clone());
                for a in &self.apps {
                    if a.folder.as_deref() == Some(name.as_str()) {
                        out.push(a.clone());
                    }
                }
            } else {
                out.push(self.apps[i].clone());
            }
        }
        self.apps = out;
    }

    fn folder_exists(&self, name: &str) -> bool {
        self.apps.iter().filter(|a| a.folder.as_deref() == Some(name)).count() >= 2
    }

    fn fix_view(&mut self) {
        if let Some(name) = self.folder_view.clone()
            && !self.folder_exists(&name)
        {
            self.folder_view = None;
            self.scroll = 0.0;
        }
    }

    fn new_folder_name(&self) -> String {
        let base = tr("New folder");
        let used = |name: &str| self.apps.iter().any(|a| a.folder.as_deref() == Some(name));
        if !used(&base) {
            return base.to_string();
        }
        (2..1000)
            .map(|n| format!("{base} {n}"))
            .find(|name| !used(name))
            .unwrap_or_else(|| format!("{base} {}", std::process::id()))
    }

    /// False when it is there already, isn't an app, or the grid is full.
    fn add(&mut self, app: LauncherApp) -> bool {
        if self.apps.len() >= MAX_APPS || !opens(&app.target) {
            return false;
        }
        if self.apps.iter().any(|a| a.target.eq_ignore_ascii_case(&app.target)) {
            return false;
        }
        self.apps.push(app);
        self.normalize();
        self.save();
        true
    }

    fn add_many(&mut self, apps: impl IntoIterator<Item = LauncherApp>) -> usize {
        let before = self.apps.len();
        for app in apps {
            if self.apps.len() >= MAX_APPS {
                break;
            }
            if !opens(&app.target) || self.apps.iter().any(|a| a.target.eq_ignore_ascii_case(&app.target)) {
                continue;
            }
            self.apps.push(app);
        }
        let added = self.apps.len() - before;
        if added > 0 {
            self.normalize();
            self.save();
        }
        added
    }

    fn remove(&mut self, i: usize) {
        if i < self.apps.len() {
            self.apps.remove(i);
            self.normalize();
            self.fix_view();
            self.save();
        }
    }

    /// Takes an app out of the folder shown; it returns to the grid.
    fn remove_from_folder(&mut self, i: usize) {
        let Some(app) = self.apps.get(i).cloned() else { return };
        let Some(folder) = app.folder.clone() else {
            self.remove(i);
            return;
        };
        self.apps.remove(i);
        let at = self
            .apps
            .iter()
            .rposition(|a| a.folder.as_deref() == Some(folder.as_str()))
            .map(|p| p + 1)
            .unwrap_or(self.apps.len());
        let mut loose = app;
        loose.folder = None;
        self.apps.insert(at.min(self.apps.len()), loose);
        self.normalize();
        self.fix_view();
        self.save();
    }

    /// Puts two loose apps into a new folder where the first of them stood.
    fn group(&mut self, a: usize, b: usize) {
        if a == b || a >= self.apps.len() || b >= self.apps.len() {
            return;
        }
        if self.apps[a].folder.is_some() || self.apps[b].folder.is_some() {
            return;
        }
        let name = self.new_folder_name();
        let (first, second) = (a.min(b), a.max(b));
        let mut second_app = self.apps.remove(second);
        let mut first_app = self.apps.remove(first);
        first_app.folder = Some(name.clone());
        second_app.folder = Some(name);
        self.apps.insert(first, first_app);
        self.apps.insert(first + 1, second_app);
        self.save();
    }

    fn move_into_folder(&mut self, i: usize, folder: &str) {
        if i >= self.apps.len() || self.apps[i].folder.is_some() || !self.folder_exists(folder) {
            return;
        }
        let mut app = self.apps.remove(i);
        app.folder = Some(folder.to_string());
        let at = self
            .apps
            .iter()
            .rposition(|a| a.folder.as_deref() == Some(folder))
            .map(|p| p + 1)
            .unwrap_or(self.apps.len());
        self.apps.insert(at, app);
        self.save();
    }

    fn rename_folder(&mut self, old: &str, new: &str) -> bool {
        let new: String = new.trim().chars().take(FOLDER_NAME_MOST).collect();
        if new.is_empty() || new == old {
            return false;
        }
        for a in &mut self.apps {
            if a.folder.as_deref() == Some(old) {
                a.folder = Some(new.clone());
            }
        }
        if self.folder_view.as_deref() == Some(old) {
            self.folder_view = Some(new.clone());
        }
        self.normalize();
        self.save();
        true
    }

    /// Tiles in display order: loose apps and one tile per folder.
    fn tile_refs(&self) -> Vec<TileRef> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.apps.len() {
            match self.apps[i].folder.clone() {
                None => {
                    out.push(TileRef::App(i));
                    i += 1;
                }
                Some(name) => {
                    out.push(TileRef::Folder(name.clone()));
                    while i < self.apps.len() && self.apps[i].folder.as_deref() == Some(name.as_str()) {
                        i += 1;
                    }
                }
            }
        }
        out
    }

    fn query(&self) -> String {
        self.search.text.trim().to_lowercase()
    }

    fn matches(name: &str, q: &str) -> bool {
        q.is_empty() || crate::search::score(name, q).is_some()
    }

    /// Apps matching the search, across folders too, best matches first.
    fn search_tiles(&self, q: &str) -> Vec<TileRef> {
        let mut rows: Vec<(u32, usize)> = self
            .apps
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                crate::search::score(&a.name, q).map(|s| {
                    let lift = self.usage.lift_key(&key_for_launcher(&a.target));
                    (if s == 0 { 0 } else { s.saturating_sub(lift).max(1) }, i)
                })
            })
            .collect();
        rows.sort_by_key(|(s, i)| (*s, *i));
        rows.into_iter().map(|(_, i)| TileRef::App(i)).collect()
    }

    /// The apps in a folder, filtered and ranked by the search.
    fn folder_tiles(&self, name: &str) -> Vec<TileRef> {
        let q = self.query();
        let mut rows: Vec<(u32, usize)> = self
            .apps
            .iter()
            .enumerate()
            .filter(|(_, a)| a.folder.as_deref() == Some(name))
            .filter_map(|(i, a)| {
                if q.is_empty() {
                    Some((0, i))
                } else {
                    crate::search::score(&a.name, &q).map(|s| {
                        let lift = self.usage.lift_key(&key_for_launcher(&a.target));
                        (if s == 0 { 0 } else { s.saturating_sub(lift).max(1) }, i)
                    })
                }
            })
            .collect();
        rows.sort_by_key(|(s, i)| (*s, *i));
        rows.into_iter().map(|(_, i)| TileRef::App(i)).collect()
    }

    /// Windows' apps matching the search, best matches first.
    fn all_list(&self) -> Vec<usize> {
        let q = self.query();
        let mut rows: Vec<(u32, usize)> = self
            .all
            .iter()
            .enumerate()
            .filter_map(|(i, (name, id))| {
                if q.is_empty() {
                    Some((0, i))
                } else {
                    crate::search::score(name, &q).map(|s| {
                        let lift = self.usage.lift_key(&key_for_launcher(&installed_target(id)));
                        (if s == 0 { 0 } else { s.saturating_sub(lift).max(1) }, i)
                    })
                }
            })
            .collect();
        rows.sort_by_key(|(s, i)| (*s, *i));
        rows.into_iter().map(|(_, i)| i).collect()
    }

    /// Actionable tiles of the grid, without the Add tile.
    fn grid_items(&self) -> Vec<TileRef> {
        let q = self.query();
        if let Some(name) = &self.folder_view {
            self.folder_tiles(name)
        } else if !q.is_empty() {
            self.search_tiles(&q)
        } else {
            self.tile_refs()
        }
    }

    fn pick(&mut self, i: usize, ctx: &mut Ctx) {
        if let Some((name, id)) = self.all.get(i) {
            let folder = self.folder_view.clone().filter(|f| self.folder_exists(f));
            let app = LauncherApp { name: name.chars().take(32).collect(), target: installed_target(id), folder };
            if self.add(app) {
                crate::ui::app_icons::start(ctx.tx.clone());
            }
            self.show_all = false;
            self.scroll = 0.0;
            self.selected = 0;
        }
    }

    fn activate_selected(&mut self, ctx: &mut Ctx) {
        if self.show_all {
            let list = self.all_list();
            if let Some(&idx) = list.get(self.selected) {
                self.pick(idx, ctx);
            }
            return;
        }
        let items = self.grid_items();
        if let Some(item) = items.get(self.selected).cloned() {
            match item {
                TileRef::App(i) => {
                    self.blur_search();
                    self.open(i, ctx);
                }
                TileRef::Folder(name) => {
                    self.clear_search();
                    self.folder_view = Some(name);
                    self.scroll = 0.0;
                    self.selected = 0;
                }
                TileRef::Add => {}
            }
        }
    }

    fn reorder_tiles(&mut self, item: &DragItem, target: &TileRef, before: bool) {
        let mut keys = self.tile_refs();
        let source = match item {
            DragItem::App(i) => TileRef::App(*i),
            DragItem::Folder(f) => TileRef::Folder(f.clone()),
        };
        let Some(at) = keys.iter().position(|k| *k == source) else { return };
        keys.remove(at);
        if !matches!(target, TileRef::Add) {
            let Some(dst) = keys.iter().position(|k| k == target) else { return };
            keys.insert(if before { dst } else { dst + 1 }, source);
        }
        let old = self.apps.clone();
        let mut out = Vec::with_capacity(old.len());
        for key in keys {
            match key {
                TileRef::App(i) => {
                    if let Some(a) = old.get(i) {
                        out.push(a.clone());
                    }
                }
                TileRef::Folder(f) => {
                    for a in &old {
                        if a.folder.as_deref() == Some(f.as_str()) {
                            out.push(a.clone());
                        }
                    }
                }
                TileRef::Add => {}
            }
        }
        self.apps = out;
        self.normalize();
        self.save();
    }

    fn reorder_in_folder(&mut self, i: usize, target: &TileRef, before: bool) {
        let Some(folder) = self.apps.get(i).and_then(|a| a.folder.clone()) else { return };
        match target {
            TileRef::App(j) if *j != i && self.apps.get(*j).and_then(|a| a.folder.as_deref()) == Some(folder.as_str()) => {
                let app = self.apps.remove(i);
                let j2 = if *j > i { *j - 1 } else { *j };
                let at = if before { j2 } else { j2 + 1 };
                self.apps.insert(at, app);
                self.save();
            }
            TileRef::Add => {
                let app = self.apps.remove(i);
                let at = self
                    .apps
                    .iter()
                    .rposition(|a| a.folder.as_deref() == Some(folder.as_str()))
                    .map(|p| p + 1)
                    .unwrap_or(self.apps.len());
                self.apps.insert(at, app);
                self.save();
            }
            _ => {}
        }
    }

    fn drop_at(&self, item: &DragItem, x: f32, y: f32) -> Drop {
        let direct = self.tiles.iter().rev().find(|t| t.rect.contains(x, y)).cloned();
        let inside = direct.is_some();
        let Some(hit) = direct.or_else(|| {
            // Between tiles or just beside one: the nearest tile takes the drop.
            self.tiles
                .iter()
                .filter(|t| near(t.rect, x, y) <= 20.0)
                .min_by(|a, b| near(a.rect, x, y).total_cmp(&near(b.rect, x, y)))
                .cloned()
        }) else {
            return Drop::None;
        };
        let r = hit.rect;
        let left = inside && x < r.x + r.w * EDGE;
        let right = inside && x > r.x + r.w * (1.0 - EDGE);
        let center = inside && !left && !right;
        let before = if left { true } else if right { false } else { x < r.x + r.w / 2.0 };
        if self.folder_view.is_some() {
            return match (item, &hit.tile) {
                (DragItem::App(i), TileRef::App(j)) if i != j => Drop::Reorder { target: TileRef::App(*j), before },
                (DragItem::App(_), TileRef::Add) => Drop::Reorder { target: TileRef::Add, before: false },
                _ => Drop::None,
            };
        }
        match (item, &hit.tile) {
            (DragItem::App(i), TileRef::App(j)) if i != j => {
                let loose = self.apps.get(*i).is_some_and(|a| a.folder.is_none()) && self.apps.get(*j).is_some_and(|a| a.folder.is_none());
                if center && loose {
                    Drop::Group(*j)
                } else {
                    Drop::Reorder { target: hit.tile.clone(), before }
                }
            }
            (DragItem::App(_), TileRef::Folder(f)) => {
                if center {
                    Drop::IntoFolder(f.clone())
                } else {
                    Drop::Reorder { target: hit.tile.clone(), before }
                }
            }
            (DragItem::Folder(f), TileRef::App(_)) | (DragItem::Folder(f), TileRef::Folder(_)) => {
                if matches!(&hit.tile, TileRef::Folder(g) if g == f) {
                    return Drop::None;
                }
                Drop::Reorder { target: hit.tile.clone(), before }
            }
            (_, TileRef::Add) => Drop::Reorder { target: TileRef::Add, before: false },
            _ => Drop::None,
        }
    }

    fn open(&mut self, i: usize, ctx: &mut Ctx) {
        let Some(target) = self.apps.get(i).map(|a| a.target.clone()) else { return };
        if launch(&target) {
            self.usage.bump_key(&key_for_launcher(&target));
            ctx.tx.send(AppEvent::CloseIsland);
        } else {
            log::debug("launcher: the app did not start");
        }
    }

    fn start_rename(&mut self, name: &str, ctx: &mut Ctx) {
        let mut f = Field::default();
        f.text = name.chars().take(crate::ui::field::MAX_TEXT).collect();
        f.focus(ctx.hwnd);
        // Typing replaces the old name; Ctrl+A chooses it again.
        f.type_char('\u{1}');
        self.editing = Some(f);
    }

    fn commit_rename(&mut self) {
        let Some(mut field) = self.editing.take() else { return };
        field.release();
        let Some(old) = self.folder_view.clone() else { return };
        let new: String = field.text.trim().chars().take(FOLDER_NAME_MOST).collect();
        if new.is_empty() || new == old {
            return;
        }
        self.rename_folder(&old, &new);
    }

    fn cancel_rename(&mut self) {
        if let Some(mut field) = self.editing.take() {
            field.release();
        }
    }

    fn blur_search(&mut self) {
        self.search.release();
    }

    fn clear_search(&mut self) {
        self.search.text.clear();
        self.search.release();
        self.selected = 0;
    }

    fn metrics(&self, w: f32, h: f32, n: usize) -> GridMetrics {
        let auto = (((w + GAP) / (AUTO_MIN_W + GAP)).floor() as usize).clamp(1, AUTO_MAX_COLS);
        let max_cols = self.columns_pref.unwrap_or(auto).clamp(1, CUSTOM_MAX_COLS);
        let cols = n.clamp(1, max_cols);
        let tile_w = (w - GAP * (cols - 1) as f32) / cols as f32;
        let rows = n.div_ceil(cols).max(1);
        let fits = rows as f32 * (MIN_TILE_H + GAP) - GAP <= h;
        let tile_h = if fits {
            (h - GAP * (rows - 1) as f32) / rows as f32
        } else {
            (tile_w * 0.9).clamp(MIN_TILE_H, 96.0)
        };
        GridMetrics { cols, w: tile_w, h: tile_h }
    }

    fn draw_header(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let y = area.y + 3.0;
        let right = area.x + area.w;
        let add_w = button_width(p, &tr("Add app"));
        let add_x = right - add_w;
        button_at(p, add_x, y, add_w, &tr("Add app"), GLYPH_ADD, hits, Action::Launcher(LauncherAction::Add));
        if self.show_all {
            let back_w = button_width(p, &tr("Back"));
            button_at(p, area.x, y, back_w, &tr("Back"), GLYPH_BACK, hits, Action::Launcher(LauncherAction::Back));
            return;
        }
        let folder_w = button_width(p, &tr("Add folder"));
        let folder_x = add_x - GAP - folder_w;
        button_at(p, folder_x, y, folder_w, &tr("Add folder"), GLYPH_FOLDER, hits, Action::Launcher(LauncherAction::AddFolder));
        if let Some(folder) = self.folder_view.clone() {
            let back_w = button_width(p, &tr("Back"));
            button_at(p, area.x, y, back_w, &tr("Back"), GLYPH_BACK, hits, Action::Launcher(LauncherAction::Back));
            let all_w = button_width(p, &tr("All apps"));
            let all_x = folder_x - GAP - all_w;
            button_at(p, all_x, y, all_w, &tr("All apps"), GLYPH_APPS, hits, Action::Launcher(LauncherAction::AllApps));
            let field_x = area.x + back_w + GAP;
            let field_w = all_x - GAP - field_x;
            if field_w > 40.0 {
                self.draw_folder_name(p, RectF { x: field_x, y, w: field_w, h: BUTTON_H }, &folder, hits);
            }
            return;
        }
        let all_w = button_width(p, &tr("All apps"));
        button_at(p, folder_x - GAP - all_w, y, all_w, &tr("All apps"), GLYPH_APPS, hits, Action::Launcher(LauncherAction::AllApps));
    }

    fn draw_folder_name(&mut self, p: &mut Painter, r: RectF, folder: &str, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        if let Some(field) = &self.editing {
            p.round_rect(r, BUTTON_H / 2.0, faint(theme.accent, 0x30));
            field.draw(p, RectF { x: r.x + 12.0, w: r.w - 24.0, ..r }, "", 12.0);
        } else {
            p.round_rect(r, BUTTON_H / 2.0, faint(theme.text, 0x12));
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, ellipsis: true, ..TextStyle::default() };
            p.text(folder, RectF { x: r.x + 12.0, w: r.w - 24.0 - 18.0, ..r }, &st);
            p.icon(GLYPH_EDIT, RectF { x: r.x + r.w - 12.0 - 13.0, w: 13.0, ..r }, 11.0, theme.subtext);
        }
        hits.push(HitRegion { rect: r, action: Action::Launcher(LauncherAction::Rename), drag: false });
    }

    fn draw_search(&mut self, p: &mut Painter, row: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let label = tr("Hide desktop icons");
        let st = TextStyle { size: 11.5, weight: 600, ..TextStyle::default() };
        let tw = (12.0 + 13.0 + 5.0 + p.text_width(label, &st).ceil() + 10.0 + 28.0 + 10.0).max(104.0);
        let toggle = RectF { x: row.x + row.w - tw, y: row.y + 2.0, w: tw, h: SEARCH_H - 4.0 };
        let r = RectF { x: row.x, y: row.y + 2.0, w: (row.w - tw - GAP).max(60.0), h: SEARCH_H - 4.0 };
        let active = self.search.active();
        p.round_rect(r, r.h / 2.0, faint(theme.text, if active { 0x26 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: r.x + 11.0, w: 14.0, ..r }, 11.0, theme.subtext);
        self.search.draw(p, RectF { x: r.x + 31.0, w: r.w - 43.0, ..r }, &tr("Search apps"), 12.0);
        hits.push(HitRegion { rect: r, action: Action::Launcher(LauncherAction::Search), drag: false });
        let hidden = self.desktop_hidden;
        p.round_rect(toggle, toggle.h / 2.0, if hidden { faint(theme.accent, 0x30) } else { faint(theme.text, 0x14) });
        p.icon(GLYPH_DESKTOP, RectF { x: toggle.x + 11.0, w: 13.0, ..toggle }, 11.0, if hidden { theme.accent } else { theme.subtext });
        let ts = TextStyle { size: 11.5, weight: 600, color: theme.text, ellipsis: true, ..TextStyle::default() };
        p.text(label, RectF { x: toggle.x + 29.0, w: toggle.w - 29.0 - 38.0, ..toggle }, &ts);
        let sw = RectF { x: toggle.x + toggle.w - 12.0 - 26.0, y: toggle.y + (toggle.h - 14.0) / 2.0, w: 26.0, h: 14.0 };
        p.round_rect(sw, 7.0, if hidden { theme.accent } else { faint(theme.text, 0x33) });
        let kx = if hidden { sw.x + sw.w - 7.0 } else { sw.x + 7.0 };
        p.round_rect(RectF { x: kx - 5.0, y: sw.y + 2.0, w: 10.0, h: 10.0 }, 5.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
        hits.push(HitRegion { rect: toggle, action: Action::Launcher(LauncherAction::ToggleDesktopIcons), drag: false });
    }

    fn draw_grid(&mut self, p: &mut Painter, body: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let q = self.query();
        let filtering = !q.is_empty();
        let folder = self.folder_view.clone();
        let mut items = self.grid_items();
        if !filtering {
            items.push(TileRef::Add);
        }
        if items.is_empty() {
            self.tiles.clear();
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            if folder.is_none() && !filtering && self.apps.is_empty() {
                p.text(&tr("No apps yet"), RectF { y: body.y + body.h / 2.0 - 42.0, h: 20.0, ..body }, &st);
                let w = 150.0;
                let r = RectF { x: body.x + (body.w - w) / 2.0, y: body.y + body.h / 2.0 - 12.0, w, h: 34.0 };
                p.round_rect(r, 17.0, faint(theme.text, 0x1A));
                p.icon(GLYPH_ADD, RectF { x: r.x + 14.0, w: 14.0, ..r }, 12.0, theme.accent);
                let bs = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
                p.text(&tr("Add app"), RectF { x: r.x + 34.0, w: w - 44.0, ..r }, &bs);
                hits.push(HitRegion { rect: r, action: Action::Launcher(LauncherAction::Add), drag: false });
            } else {
                let words = if filtering { tr("No apps found") } else { tr("No apps yet") };
                p.text(&words, RectF { y: body.y + body.h / 2.0 - 10.0, h: 20.0, ..body }, &st);
            }
            return;
        }
        let n = items.len();
        let m = self.metrics(body.w, body.h, n);
        self.grid_cols = m.cols;
        self.grid_tile_h = m.h;
        let rows = n.div_ceil(m.cols);
        let step = m.h + GAP;
        let content = rows as f32 * step - GAP;
        self.scroll = self.scroll.clamp(0.0, (content - body.h).max(0.0));
        crate::ui::scroll::report(body, self.scroll, content, false, WHEEL_STEP);
        p.push_clip(body);
        let actionable = n - usize::from(!filtering);
        self.selected = self.selected.min(actionable.saturating_sub(1));
        let first_row = (self.scroll / step).floor().max(0.0) as usize;
        let last_row = ((self.scroll + body.h) / step).ceil() as usize;
        let start = (first_row * m.cols).min(n);
        let end = ((last_row + 1) * m.cols).min(n);
        let mut tile_hits = Vec::with_capacity(end.saturating_sub(start));
        for i in start..end {
            let item = &items[i];
            let r = tile_at(i, m.cols, m.w, m.h, body, self.scroll);
            let Some(shown) = seen(r, body) else { continue };
            tile_hits.push(TileHit { rect: r, tile: item.clone() });
            if i < actionable && i == self.selected {
                p.round_rect_stroke(r, RADIUS, 1.5, theme.accent);
            }
            match item {
                TileRef::App(idx) => {
                    let Some(app) = self.apps.get(*idx) else { continue };
                    draw_tile(p, r, &app.name, &app.target);
                    hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Open(*idx)), drag: false });
                    let x = RectF { x: r.x + r.w - 22.0, y: r.y + 4.0, w: 18.0, h: 18.0 };
                    p.round_rect(x, 9.0, faint(theme.text, 0x28));
                    p.icon(GLYPH_CLOSE, x, 8.0, theme.subtext);
                    if let Some(visible) = seen(x, body) {
                        hits.push(HitRegion { rect: visible, action: Action::Launcher(LauncherAction::Remove(*idx)), drag: false });
                    }
                }
                TileRef::Folder(name) => {
                    let members: Vec<&LauncherApp> = self.apps.iter().filter(|a| a.folder.as_deref() == Some(name.as_str())).collect();
                    draw_folder_tile(p, r, name, &members);
                    hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::OpenFolder(name.clone())), drag: false });
                    let x = RectF { x: r.x + 4.0, y: r.y + 4.0, w: 18.0, h: 18.0 };
                    p.round_rect(x, 9.0, faint(theme.text, 0x28));
                    p.icon(GLYPH_EDIT, x, 8.0, theme.subtext);
                    if let Some(visible) = seen(x, body) {
                        hits.push(HitRegion { rect: visible, action: Action::Launcher(LauncherAction::RenameFolder(name.clone())), drag: false });
                    }
                }
                TileRef::Add => {
                    draw_add_tile(p, r);
                    hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Add), drag: false });
                }
            }
        }
        if let Some(drag) = self.drag.as_ref().filter(|d| d.moved) {
            let drop = self.drop_at(&drag.item, drag.at.0, drag.at.1);
            match &drop {
                Drop::Group(j) => {
                    if let Some(r) = tile_hits.iter().find(|h| h.tile == TileRef::App(*j)).map(|h| h.rect) {
                        p.round_rect_stroke(r, RADIUS, 2.0, theme.accent);
                    }
                }
                Drop::IntoFolder(f) => {
                    if let Some(r) = tile_hits.iter().find(|h| h.tile == TileRef::Folder(f.clone())).map(|h| h.rect) {
                        p.round_rect_stroke(r, RADIUS, 2.0, theme.accent);
                    }
                }
                Drop::Reorder { target, before } => {
                    if let Some(r) = tile_hits.iter().find(|h| h.tile == *target).map(|h| h.rect) {
                        let x = if *before { r.x - 4.0 } else { r.x + r.w + 1.0 };
                        p.round_rect(RectF { x, y: r.y + 4.0, w: 3.0, h: r.h - 8.0 }, 1.5, theme.accent);
                    }
                }
                Drop::None => {}
            }
            let icon = RectF { x: drag.at.0 - 20.0, y: drag.at.1 - 20.0, w: 40.0, h: 40.0 };
            p.round_rect(RectF { x: icon.x - 4.0, y: icon.y - 4.0, w: 48.0, h: 48.0 }, 12.0, faint(theme.text, 0x24));
            match &drag.item {
                DragItem::App(i) => {
                    if let Some(app) = self.apps.get(*i) {
                        match crate::ui::app_icons::get(&app.target) {
                            Some(bmp) => p.scaled_image(&bmp, icon),
                            None => p.icon(GLYPH_APPS, icon, 24.0, theme.subtext),
                        }
                    }
                }
                DragItem::Folder(f) => {
                    let members: Vec<&LauncherApp> = self.apps.iter().filter(|a| a.folder.as_deref() == Some(f.as_str())).collect();
                    draw_folder_preview(p, icon, &members);
                }
            }
        }
        p.pop_clip();
        self.tiles = tile_hits;
    }

    fn draw_all(&mut self, p: &mut Painter, body: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        self.tiles.clear();
        let hint = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
        p.text(&tr("Click to add"), RectF { h: HINT_H, ..body }, &hint);
        let grid = RectF { y: body.y + HINT_H, h: body.h - HINT_H, ..body };
        if grid.h <= 0.0 {
            return;
        }
        if self.all.is_empty() {
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            let words = if self.loading { tr("Looking for apps on this PC\u{2026}") } else { tr("No apps found") };
            p.text(&words, RectF { y: grid.y + grid.h / 2.0 - 10.0, h: 20.0, ..grid }, &st);
            return;
        }
        let list = self.all_list();
        if list.is_empty() {
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(&tr("No apps found"), RectF { y: grid.y + grid.h / 2.0 - 10.0, h: 20.0, ..grid }, &st);
            return;
        }
        let m = self.metrics(grid.w, grid.h, list.len());
        self.grid_cols = m.cols;
        self.grid_tile_h = m.h;
        let rows = list.len().div_ceil(m.cols);
        let step = m.h + GAP;
        let content = rows as f32 * step - GAP;
        self.scroll = self.scroll.clamp(0.0, (content - grid.h).max(0.0));
        crate::ui::scroll::report(grid, self.scroll, content, false, WHEEL_STEP);
        p.push_clip(grid);
        self.selected = self.selected.min(list.len().saturating_sub(1));
        let first_row = (self.scroll / step).floor().max(0.0) as usize;
        let last_row = ((self.scroll + grid.h) / step).ceil() as usize;
        let start = (first_row * m.cols).min(list.len());
        let end = ((last_row + 1) * m.cols).min(list.len());
        for (i, &idx) in list.iter().enumerate().take(end).skip(start) {
            let r = tile_at(i, m.cols, m.w, m.h, grid, self.scroll);
            let Some(shown) = seen(r, grid) else { continue };
            let (name, id) = &self.all[idx];
            let target = installed_target(id);
            draw_tile(p, r, name, &target);
            if i == self.selected {
                p.round_rect_stroke(r, RADIUS, 1.5, theme.accent);
            }
            hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Pick(idx)), drag: false });
        }
        p.pop_clip();
    }
}

/// A program or an app Windows lists; not a web page.
fn opens(target: &str) -> bool {
    crate::ai::opens(target) && !crate::ai::is_site(target)
}

/// Starts an app the way the AI tab does.
fn launch(target: &str) -> bool {
    if !opens(target) {
        return false;
    }
    if crate::taskbar::pins::invoke_item(target) {
        return true;
    }
    crate::controls::system::open(target);
    true
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn button_width(p: &Painter, label: &str) -> f32 {
    let st = TextStyle { size: 11.5, weight: 600, ..TextStyle::default() };
    (12.0 + 13.0 + 5.0 + p.text_width(label, &st).ceil() + 12.0).max(58.0)
}

fn button_at(p: &mut Painter, x: f32, y: f32, w: f32, label: &str, glyph: char, hits: &mut Vec<HitRegion>, action: Action) {
    let theme = p.theme.clone();
    let r = RectF { x, y, w, h: BUTTON_H };
    p.round_rect(r, BUTTON_H / 2.0, faint(theme.text, 0x1A));
    p.icon(glyph, RectF { x: r.x + 10.0, w: 13.0, ..r }, 11.0, theme.subtext);
    let st = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
    p.text(label, RectF { x: r.x + 10.0 + 13.0 + 5.0, w: w - 38.0, ..r }, &st);
    hits.push(HitRegion { rect: r, action, drag: false });
}

/// How far a point is from a rectangle (0 inside).
fn near(r: RectF, x: f32, y: f32) -> f32 {
    let dx = (r.x - x).max(x - (r.x + r.w)).max(0.0);
    let dy = (r.y - y).max(y - (r.y + r.h)).max(0.0);
    dx.hypot(dy)
}

/// The part of a tile that is on view.
fn seen(r: RectF, body: RectF) -> Option<RectF> {
    let top = r.y.max(body.y);
    let bottom = (r.y + r.h).min(body.y + body.h);
    (bottom > top).then(|| RectF { y: top, h: bottom - top, ..r })
}

fn tile_at(i: usize, cols: usize, w: f32, h: f32, body: RectF, scroll: f32) -> RectF {
    RectF {
        x: body.x + (i % cols) as f32 * (w + GAP),
        y: body.y + (i / cols) as f32 * (h + GAP) - scroll,
        w,
        h,
    }
}

/// Where a tile's picture and name sit: the picture follows the tile's size.
fn tile_content(r: RectF) -> (RectF, f32) {
    let side = (r.w.min(r.h) * 0.46).clamp(20.0, 56.0);
    let content_h = side + 8.0 + LABEL_H;
    let top = r.y + ((r.h - content_h) / 2.0).max(6.0);
    let icon = RectF { x: r.x + (r.w - side) / 2.0, y: top, w: side, h: side };
    (icon, top + side + 8.0)
}

fn draw_tile(p: &mut Painter, r: RectF, name: &str, target: &str) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let (icon, label_y) = tile_content(r);
    let glyph = (icon.w * 0.62).max(16.0);
    match crate::ui::app_icons::get(target) {
        Some(bmp) => p.scaled_image(&bmp, icon),
        None => p.icon(GLYPH_APPS, icon, glyph, theme.subtext),
    }
    let st = TextStyle { size: 10.5, weight: 500, color: theme.text, align: Align::Center, ellipsis: true, ..TextStyle::default() };
    p.text(name, RectF { x: r.x + 4.0, y: label_y, w: r.w - 8.0, h: LABEL_H }, &st);
}

fn draw_folder_preview(p: &mut Painter, r: RectF, apps: &[&LauncherApp]) {
    let theme = p.theme.clone();
    let mini = |p: &mut Painter, rect: RectF, app: &LauncherApp| match crate::ui::app_icons::get(&app.target) {
        Some(bmp) => p.scaled_image(&bmp, rect),
        None => p.icon(GLYPH_APPS, rect, rect.w * 0.8, theme.subtext),
    };
    match apps.len().min(4) {
        0 => {}
        1 => {
            let s = r.w * 0.62;
            mini(p, RectF { x: r.x + (r.w - s) / 2.0, y: r.y + (r.h - s) / 2.0, w: s, h: s }, apps[0]);
        }
        2 => {
            let s = r.w * 0.44;
            let g = r.w * 0.08;
            let x0 = r.x + (r.w - (2.0 * s + g)) / 2.0;
            let y0 = r.y + (r.h - s) / 2.0;
            for (k, app) in apps.iter().take(2).enumerate() {
                mini(p, RectF { x: x0 + k as f32 * (s + g), y: y0, w: s, h: s }, app);
            }
        }
        _ => {
            let s = r.w * 0.44;
            let g = r.w * 0.08;
            let x0 = r.x + (r.w - (2.0 * s + g)) / 2.0;
            let y0 = r.y + (r.h - (2.0 * s + g)) / 2.0;
            for (k, app) in apps.iter().take(4).enumerate() {
                let x = x0 + (k % 2) as f32 * (s + g);
                let y = y0 + (k / 2) as f32 * (s + g);
                mini(p, RectF { x, y, w: s, h: s }, app);
            }
        }
    }
}

fn draw_folder_tile(p: &mut Painter, r: RectF, name: &str, apps: &[&LauncherApp]) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let (icon, label_y) = tile_content(r);
    draw_folder_preview(p, icon, apps);
    let st = TextStyle { size: 10.5, weight: 500, color: theme.text, align: Align::Center, ellipsis: true, ..TextStyle::default() };
    p.text(name, RectF { x: r.x + 4.0, y: label_y, w: r.w - 8.0, h: LABEL_H }, &st);
}

fn draw_add_tile(p: &mut Painter, r: RectF) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let (icon, label_y) = tile_content(r);
    p.icon(GLYPH_ADD, icon, (icon.w * 0.62).max(16.0), theme.accent);
    let st = TextStyle { size: 10.5, weight: 500, color: theme.text, align: Align::Center, ellipsis: true, ..TextStyle::default() };
    p.text(&tr("Add app"), RectF { x: r.x + 4.0, y: label_y, w: r.w - 8.0, h: LABEL_H }, &st);
}

impl Panel for LauncherPanel {
    fn id(&self) -> PanelId {
        PanelId::Apps
    }

    fn expanded_size(&self, cfg: &crate::config::Config, max_w: f32, max_h: f32) -> Option<(f32, f32)> {
        self.adaptive_expanded(cfg, max_w, max_h)
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.file.is_none() {
            self.load(data_dir().join("apps.json"));
        }
        if !self.usage.is_loaded() {
            self.usage = Usage::load(data_dir().join("search-usage.json"));
        }
        self.columns_pref = columns_from_config(&ctx.cfg.apps.columns);
        self.desktop_hidden = crate::window::desktop::hidden().unwrap_or(ctx.cfg.general.hide_desktop_icons);
        self.selected = 0;
        if !self.apps.is_empty() {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.commit_rename();
        self.clear_search();
        self.show_all = false;
        self.folder_view = None;
        self.scroll = 0.0;
        self.drag = None;
        self.tiles.clear();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw_header(p, area, hits);
        self.draw_search(p, RectF { y: area.y + HEADER_H, h: SEARCH_H, ..area }, hits);
        let body = RectF { y: area.y + HEADER_H + SEARCH_H, h: area.h - HEADER_H - SEARCH_H, ..area };
        self.body = body;
        if self.show_all {
            self.draw_all(p, body, hits);
        } else {
            self.draw_grid(p, body, hits);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Launcher(a) = a else { return false };
        if !matches!(a, LauncherAction::Rename) {
            self.commit_rename();
        }
        match a {
            LauncherAction::Add => {
                self.blur_search();
                self.pending_folder = Some(self.folder_view.clone().filter(|f| self.folder_exists(f)));
                choose(ctx.tx.clone());
            }
            LauncherAction::AddFolder => {
                self.blur_search();
                self.pending_folder = Some(self.folder_view.clone().filter(|f| self.folder_exists(f)));
                choose_folder(ctx.tx.clone());
            }
            LauncherAction::ToggleDesktopIcons => {
                let hide = !self.desktop_hidden;
                self.desktop_hidden = hide;
                crate::window::desktop::set_hidden(hide);
                if let Err(e) = crate::settings::edit::save_keys("general", &[("hide_desktop_icons", &hide.to_string())]) {
                    log::debug(&format!("saving desktop icons failed: {e}"));
                }
            }
            LauncherAction::AllApps => {
                self.clear_search();
                self.show_all = true;
                self.scroll = 0.0;
                self.drag = None;
                self.selected = 0;
                if self.all.is_empty() && !self.loading {
                    self.loading = true;
                    all_apps(ctx.tx.clone());
                }
            }
            LauncherAction::Back => {
                self.clear_search();
                self.cancel_rename();
                if self.show_all {
                    self.show_all = false;
                } else {
                    self.folder_view = None;
                }
                self.scroll = 0.0;
                self.drag = None;
                self.selected = 0;
            }
            LauncherAction::Open(i) => {
                self.blur_search();
                self.open(*i, ctx);
            }
            LauncherAction::Remove(i) => {
                self.blur_search();
                if self.folder_view.is_some() {
                    self.remove_from_folder(*i);
                } else {
                    self.remove(*i);
                }
            }
            LauncherAction::Pick(i) => self.pick(*i, ctx),
            LauncherAction::OpenFolder(name) => {
                if self.folder_exists(name) {
                    self.clear_search();
                    self.folder_view = Some(name.clone());
                    self.scroll = 0.0;
                    self.drag = None;
                    self.selected = 0;
                }
            }
            LauncherAction::RenameFolder(name) => {
                if self.folder_exists(name) {
                    self.clear_search();
                    self.folder_view = Some(name.clone());
                    self.scroll = 0.0;
                    self.selected = 0;
                    self.start_rename(name, ctx);
                }
            }
            LauncherAction::Rename => {
                if self.editing.is_none()
                    && let Some(name) = self.folder_view.clone().filter(|f| self.folder_exists(f))
                {
                    self.blur_search();
                    self.start_rename(&name, ctx);
                }
            }
            LauncherAction::Search => {
                self.search.focus(ctx.hwnd);
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Launcher(News::Picked(app)) => {
                let folder = self
                    .pending_folder
                    .take()
                    .unwrap_or_else(|| self.folder_view.clone())
                    .filter(|f| self.folder_exists(f));
                let mut app = app.clone();
                app.folder = folder;
                if self.add(app) {
                    crate::ui::app_icons::start(ctx.tx.clone());
                }
                true
            }
            AppEvent::Launcher(News::PickedFolder(apps)) => {
                let folder = self
                    .pending_folder
                    .take()
                    .unwrap_or_else(|| self.folder_view.clone())
                    .filter(|f| self.folder_exists(f));
                let added: Vec<LauncherApp> = apps
                    .iter()
                    .cloned()
                    .map(|mut app| {
                        app.folder = folder.clone();
                        app
                    })
                    .collect();
                if self.add_many(added) > 0 {
                    crate::ui::app_icons::start(ctx.tx.clone());
                }
                true
            }
            AppEvent::Launcher(News::All(list)) => {
                self.all = list.clone();
                self.loading = false;
                true
            }
            _ => false,
        }
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        if self.editing.is_some() {
            match c {
                '\r' => self.commit_rename(),
                '\u{1b}' => self.cancel_rename(),
                c => {
                    if let Some(field) = &mut self.editing {
                        field.type_char(c);
                    }
                }
            }
            return true;
        }
        if self.search.active() {
            match c {
                '\r' => self.activate_selected(ctx),
                '\u{1b}' => {
                    if self.search.text.is_empty() {
                        self.search.release();
                    } else {
                        self.search.text.clear();
                    }
                    self.selected = 0;
                }
                c => {
                    self.search.type_char(c);
                    self.selected = 0;
                }
            }
            return true;
        }
        // Typing anywhere on the tab starts a search, as in Seelen's launcher.
        if !c.is_control() {
            self.search.focus(ctx.hwnd);
            self.search.type_char(c);
            self.selected = 0;
            return true;
        }
        false
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, ctx: &mut Ctx) -> bool {
        if self.editing.is_some() {
            return false;
        }
        match key {
            VK_ESCAPE => {
                if !self.search.text.is_empty() {
                    self.search.text.clear();
                    self.selected = 0;
                } else if self.show_all || self.folder_view.is_some() {
                    self.on_action(&Action::Launcher(LauncherAction::Back), ctx);
                } else if self.search.has_keyboard() {
                    self.search.release();
                } else {
                    return false;
                }
                true
            }
            VK_RETURN => {
                self.activate_selected(ctx);
                true
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                let count = if self.show_all { self.all_list().len() } else { self.grid_items().len() };
                if count == 0 {
                    return false;
                }
                let cols = self.grid_cols.max(1);
                let tile_h = self.grid_tile_h.max(MIN_TILE_H);
                let cur = self.selected.min(count - 1);
                let next = match key {
                    VK_LEFT => cur.saturating_sub(1),
                    VK_RIGHT => (cur + 1).min(count - 1),
                    VK_UP => cur.saturating_sub(cols),
                    VK_DOWN => (cur + cols).min(count - 1),
                    _ => cur,
                };
                self.selected = next;
                let row = next / cols;
                let top = row as f32 * (tile_h + GAP);
                let view_h = if self.show_all { self.body.h - HINT_H } else { self.body.h }.max(tile_h);
                if top < self.scroll {
                    self.scroll = top;
                } else if top + tile_h > self.scroll + view_h {
                    self.scroll = top + tile_h - view_h;
                }
                true
            }
            _ => false,
        }
    }

    fn on_press(&mut self, x: f32, y: f32, _ctx: &mut Ctx) -> bool {
        if self.show_all || !self.query().is_empty() {
            return false;
        }
        if self.editing.is_some() {
            self.commit_rename();
        }
        let Some(hit) = self.tiles.iter().rev().find(|t| t.rect.contains(x, y)).cloned() else { return false };
        match &hit.tile {
            TileRef::App(i) => {
                let remove = RectF { x: hit.rect.x + hit.rect.w - 22.0, y: hit.rect.y + 4.0, w: 18.0, h: 18.0 };
                if remove.contains(x, y) {
                    return false;
                }
                self.drag = Some(Drag { item: DragItem::App(*i), start: (x, y), at: (x, y), moved: false });
                true
            }
            TileRef::Folder(name) => {
                let rename = RectF { x: hit.rect.x + 4.0, y: hit.rect.y + 4.0, w: 18.0, h: 18.0 };
                if rename.contains(x, y) {
                    return false;
                }
                self.drag = Some(Drag { item: DragItem::Folder(name.clone()), start: (x, y), at: (x, y), moved: false });
                true
            }
            TileRef::Add => false,
        }
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        if let Some(drag) = &mut self.drag {
            drag.at = (x, y);
            if !drag.moved && (x - drag.start.0).hypot(y - drag.start.1) >= DRAG_START {
                drag.moved = true;
            }
        }
    }

    fn on_press_end(&mut self, let_go: bool, ctx: &mut Ctx) -> bool {
        let Some(drag) = self.drag.take() else { return false };
        if !let_go {
            return true;
        }
        if !drag.moved {
            match drag.item {
                DragItem::App(i) => self.open(i, ctx),
                DragItem::Folder(name) => {
                    self.clear_search();
                    self.folder_view = Some(name);
                    self.scroll = 0.0;
                }
            }
            return true;
        }
        match self.drop_at(&drag.item, drag.at.0, drag.at.1) {
            Drop::Group(j) => {
                if let DragItem::App(i) = drag.item {
                    self.group(i, j);
                }
            }
            Drop::IntoFolder(folder) => {
                if let DragItem::App(i) = drag.item {
                    self.move_into_folder(i, &folder);
                }
            }
            Drop::Reorder { target, before } => match drag.item {
                DragItem::App(i) if self.folder_view.is_some() => self.reorder_in_folder(i, &target, before),
                item => self.reorder_tiles(&item, &target, before),
            },
            Drop::None => {}
        }
        true
    }

    fn holds_open(&self) -> bool {
        self.editing.as_ref().is_some_and(|f| f.has_keyboard()) || self.search.has_keyboard()
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_body = self.body.contains(x, y);
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    fn set_scroll(&mut self, v: f32) {
        self.scroll = v;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if !self.over_body {
            return false;
        }
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(name: &str) -> LauncherPanel {
        let mut p = LauncherPanel::new();
        p.load(kept::test_file(name));
        p
    }

    fn app(name: &str, target: &str) -> LauncherApp {
        LauncherApp { name: name.into(), target: target.into(), folder: None }
    }

    #[test]
    fn added_apps_are_kept_and_duplicates_are_left_out() {
        let file = kept::test_file("launcher-keep");
        let a = app("Notepad", r"C:\Windows\System32\notepad.exe");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        assert!(p.add(a.clone()));
        assert!(!p.add(a.clone()), "same target twice");
        assert!(!p.add(app("Web", "https://example.com/")), "not an app");
        drop(p);
        let p = panel("launcher-keep");
        assert_eq!(p.apps, [a]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn removing_takes_an_app_away_for_good() {
        let file = kept::test_file("launcher-remove");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(app("A", r"C:\A\a.exe"));
        p.add(app("B", r"C:\B\b.exe"));
        p.remove(0);
        p.remove(9);
        assert_eq!(p.apps.len(), 1);
        assert_eq!(p.apps[0].name, "B");
        drop(p);
        assert_eq!(panel("launcher-remove").apps.len(), 1);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_grid_fills_the_width_and_stays_inside_it() {
        let body = RectF { x: 0.0, y: 0.0, w: 528.0, h: 220.0 };
        let p = LauncherPanel::new();
        let m = p.metrics(body.w, body.h, 12);
        assert!((3..=12).contains(&m.cols));
        for i in 0..12 {
            let r = tile_at(i, m.cols, m.w, m.h, body, 0.0);
            assert!(r.x >= 0.0 && r.x + r.w <= body.w + 0.01);
        }
        // Few tiles stretch like the AI tab; a full grid keeps a compact height and scrolls.
        let few = p.metrics(body.w, body.h, 2);
        assert_eq!(few.cols, 2);
        assert!((few.h - body.h).abs() < 0.01);
        let many = p.metrics(body.w, body.h, 40);
        assert_eq!(many.cols, 8);
        assert!(many.h < body.h);
        // A custom column count wins.
        let mut custom = LauncherPanel::new();
        custom.columns_pref = Some(4);
        assert_eq!(custom.metrics(body.w, body.h, 40).cols, 4);
        assert_eq!(columns_from_config("auto"), None);
        assert_eq!(columns_from_config("6"), Some(6));
        assert_eq!(columns_from_config("12"), Some(12));
        assert_eq!(columns_from_config("99"), None);
    }

    #[test]
    fn the_open_island_grows_with_more_apps() {
        let cfg = crate::config::Config::default();
        let mut p = LauncherPanel::new();
        assert_eq!(p.adaptive_expanded(&cfg, 1200.0, 560.0), None);
        p.apps = (0..14)
            .map(|i| app(&format!("App {i}"), &format!(r"C:\A\a{i}.exe")))
            .collect();
        let (w, h) = p.adaptive_expanded(&cfg, 1200.0, 560.0).unwrap();
        assert!(w > cfg.island.expanded_w, "wider for more columns");
        assert_eq!(h, cfg.island.expanded_h, "two rows still fit");
        let body_w = w - 2.0 * crate::ui::tabs::PANEL_INSET - 2.0 * crate::layout::SHOULDER_DIP;
        let body_h = h - crate::ui::tabs::TAB_ROW_HEIGHT - 6.0 - crate::ui::tabs::PANEL_INSET - HEADER_H - SEARCH_H;
        assert_eq!(p.metrics(body_w, body_h, 15).cols, 10);
        p.apps = (0..40)
            .map(|i| app(&format!("App {i}"), &format!(r"C:\A\a{i}.exe")))
            .collect();
        let (_, h2) = p.adaptive_expanded(&cfg, 1200.0, 560.0).unwrap();
        assert!(h2 > h, "taller when more rows are needed");
    }

    #[test]
    fn the_header_offers_folder_adding_and_the_desktop_switch() {
        let area = RectF { x: 0.0, y: 0.0, w: 528.0, h: 220.0 };
        let mut panel = LauncherPanel::new();
        panel.apps = vec![app("Notepad", r"C:\A\notepad.exe")];
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("launcher-apps", 528, 220, |p| panel.draw(p, area, &mut hits));
        assert!(hits.iter().any(|h| matches!(h.action, Action::Launcher(LauncherAction::AddFolder))));
        assert!(hits.iter().any(|h| matches!(h.action, Action::Launcher(LauncherAction::ToggleDesktopIcons))));
        assert!(hits.iter().any(|h| matches!(h.action, Action::Launcher(LauncherAction::Open(0)))));
    }

    #[test]
    fn adding_a_folder_keeps_only_new_apps_and_puts_them_in_the_open_folder() {
        let file = kept::test_file("launcher-batch");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(app("A", r"C:\A\a.exe"));
        p.add(app("B", r"C:\B\b.exe"));
        p.group(0, 1);
        let folder = p.apps[0].folder.clone().unwrap();
        p.folder_view = Some(folder.clone());
        let added = p.add_many([
            LauncherApp { name: "A".into(), target: r"C:\A\a.exe".into(), folder: Some(folder.clone()) },
            LauncherApp { name: "C".into(), target: r"C:\C\c.exe".into(), folder: Some(folder.clone()) },
        ]);
        assert_eq!(added, 1);
        assert_eq!(p.apps.iter().filter(|a| a.folder.as_deref() == Some(folder.as_str())).count(), 3);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn apps_grouped_into_a_folder_are_kept_together_and_can_be_renamed() {
        let file = kept::test_file("launcher-folder");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(app("A", r"C:\A\a.exe"));
        p.add(app("B", r"C:\B\b.exe"));
        p.add(app("C", r"C:\C\c.exe"));
        p.group(0, 1);
        let name = p.apps[0].folder.clone().expect("folder name");
        assert_eq!(p.apps[0].folder.as_deref(), Some(name.as_str()));
        assert_eq!(p.apps[1].folder.as_deref(), Some(name.as_str()));
        assert_eq!(p.apps[2].folder, None);
        assert_eq!(p.tile_refs(), [TileRef::Folder(name.clone()), TileRef::App(2)]);
        assert!(p.rename_folder(&name, "  Browsers  "));
        assert_eq!(p.apps[0].folder.as_deref(), Some("Browsers"));
        assert_eq!(p.folder_view, None);
        p.folder_view = Some("Browsers".into());
        p.move_into_folder(2, "Browsers");
        assert_eq!(p.apps.iter().filter(|a| a.folder.as_deref() == Some("Browsers")).count(), 3);
        assert_eq!(p.tile_refs(), [TileRef::Folder("Browsers".into())]);
        // Taking apps out: the folder goes when only one would be left.
        let first = p.apps.iter().position(|a| a.folder.as_deref() == Some("Browsers")).unwrap();
        p.remove_from_folder(first);
        assert_eq!(p.apps.iter().filter(|a| a.folder.as_deref() == Some("Browsers")).count(), 2);
        assert_eq!(p.folder_view.as_deref(), Some("Browsers"));
        let first = p.apps.iter().position(|a| a.folder.as_deref() == Some("Browsers")).unwrap();
        p.remove_from_folder(first);
        assert!(p.apps.iter().all(|a| a.folder.is_none()));
        assert_eq!(p.folder_view, None);
        drop(p);
        let p = panel("launcher-folder");
        assert!(p.apps.iter().all(|a| a.folder.is_none()));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn dragging_tiles_reorders_them_and_a_folder_moves_as_one() {
        let file = kept::test_file("launcher-order");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(app("A", r"C:\A\a.exe"));
        p.add(app("B", r"C:\B\b.exe"));
        p.add(app("C", r"C:\C\c.exe"));
        p.group(0, 1);
        let folder = p.apps[0].folder.clone().unwrap();
        // Drag the folder after C.
        p.reorder_tiles(&DragItem::Folder(folder.clone()), &TileRef::App(2), false);
        assert_eq!(p.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["C", "A", "B"]);
        assert_eq!(p.tile_refs(), [TileRef::App(0), TileRef::Folder(folder.clone())]);
        // Drag C after the folder again.
        p.reorder_tiles(&DragItem::App(0), &TileRef::Folder(folder.clone()), false);
        assert_eq!(p.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
        // Inside a folder, apps reorder too.
        p.reorder_in_folder(0, &TileRef::App(1), false);
        assert_eq!(p.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["B", "A", "C"]);
        p.reorder_in_folder(1, &TileRef::App(0), true);
        assert_eq!(p.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
        drop(p);
        let p = panel("launcher-order");
        assert_eq!(p.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_middle_of_a_tile_groups_and_its_edges_reorder() {
        let r0 = RectF { x: 0.0, y: 0.0, w: 82.0, h: 86.0 };
        let r1 = RectF { x: 90.0, y: 0.0, w: 82.0, h: 86.0 };
        let r2 = RectF { x: 180.0, y: 0.0, w: 82.0, h: 86.0 };
        let mut p = LauncherPanel::new();
        p.apps = vec![app("A", r"C:\A\a.exe"), app("B", r"C:\B\b.exe"), app("C", r"C:\C\c.exe")];
        p.tiles = vec![
            TileHit { rect: r0, tile: TileRef::App(0) },
            TileHit { rect: r1, tile: TileRef::App(1) },
            TileHit { rect: r2, tile: TileRef::App(2) },
        ];
        assert_eq!(p.drop_at(&DragItem::App(0), r1.x + 41.0, 40.0), Drop::Group(1));
        assert_eq!(p.drop_at(&DragItem::App(2), r1.x + 5.0, 40.0), Drop::Reorder { target: TileRef::App(1), before: true });
        assert_eq!(p.drop_at(&DragItem::App(0), 176.0, 40.0), Drop::Reorder { target: TileRef::App(1), before: false });
        assert_eq!(p.drop_at(&DragItem::Folder("F".into()), r2.x + 10.0, 40.0), Drop::Reorder { target: TileRef::App(2), before: true });
        p.tiles = vec![TileHit { rect: r0, tile: TileRef::App(0) }, TileHit { rect: r1, tile: TileRef::Folder("F".into()) }];
        assert_eq!(p.drop_at(&DragItem::App(2), r1.x + 41.0, 40.0), Drop::IntoFolder("F".into()));
        assert_eq!(p.drop_at(&DragItem::App(2), r1.x + 2.0, 40.0), Drop::Reorder { target: TileRef::Folder("F".into()), before: true });
    }

    #[test]
    fn search_finds_apps_in_and_out_of_folders() {
        let file = kept::test_file("launcher-search");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(app("Notepad", r"C:\A\notepad.exe"));
        p.add(app("Chrome", r"C:\B\chrome.exe"));
        p.add(app("Notes", r"C:\C\notes.exe"));
        p.group(1, 2);
        let q = "note".to_string();
        let found: Vec<usize> = p.search_tiles(&q).into_iter().filter_map(|t| if let TileRef::App(i) = t { Some(i) } else { None }).collect();
        assert_eq!(found, [0, 2]);
        assert!(p.search_tiles("zzz").is_empty());
        let folder = p.apps[1].folder.clone().unwrap();
        p.search.text = "chrome".into();
        assert_eq!(p.folder_tiles(&folder), [TileRef::App(1)]);
        p.search.text = "zzz".into();
        assert!(p.folder_tiles(&folder).is_empty());
        std::fs::remove_file(file).unwrap();
    }
}
