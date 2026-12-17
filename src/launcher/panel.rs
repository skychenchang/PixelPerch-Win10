//! The Apps tab: a grid of apps to launch, an Add tile, and the list of
//! apps Windows knows to add more from.

use std::path::PathBuf;

use super::{LauncherApp, News, all_apps, choose, installed_target};
use crate::config::{Rgba, data_dir};
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::kept;
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEADER_H: f32 = 34.0;
const HINT_H: f32 = 22.0;
const TILE_W: f32 = 82.0;
const TILE_H: f32 = 86.0;
const GAP: f32 = 8.0;
const RADIUS: f32 = 14.0;
const ICON: f32 = 36.0;
const LABEL_H: f32 = 16.0;
const BUTTON_H: f32 = 26.0;
const WHEEL_STEP: f32 = 44.0;
const MAX_APPS: usize = 64;
const TILE_ALPHA: u8 = 0x12;

const GLYPH_ADD: char = '\u{E710}';
const GLYPH_APPS: char = '\u{E71D}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_CLOSE: char = '\u{E711}';

#[derive(Clone, Debug, PartialEq)]
pub enum LauncherAction {
    /// Pick a program or shortcut in Windows' dialog.
    Add,
    /// Show the apps Windows lists.
    AllApps,
    /// Back to the added apps.
    Back,
    /// Start the app at this place in the grid.
    Open(usize),
    Remove(usize),
    /// Add the installed app at this place in Windows' list.
    Pick(usize),
}

pub struct LauncherPanel {
    apps: Vec<LauncherApp>,
    file: Option<PathBuf>,
    /// Windows' own list, once read.
    all: Vec<(String, String)>,
    loading: bool,
    show_all: bool,
    scroll: f32,
    body: RectF,
    over_body: bool,
}

impl Default for LauncherPanel {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            file: None,
            all: Vec::new(),
            loading: false,
            show_all: false,
            scroll: 0.0,
            body: RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
            over_body: false,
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
        self.file = Some(file);
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        if let Err(e) = kept::save(file, &self.apps) {
            log::debug(&format!("keeping the apps failed: {e}"));
        }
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
        self.save();
        true
    }

    fn remove(&mut self, i: usize) {
        if i < self.apps.len() {
            self.apps.remove(i);
            self.save();
        }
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

/// The part of a tile that is on view.
fn seen(r: RectF, body: RectF) -> Option<RectF> {
    let top = r.y.max(body.y);
    let bottom = (r.y + r.h).min(body.y + body.h);
    (bottom > top).then(|| RectF { y: top, h: bottom - top, ..r })
}

fn tile_at(i: usize, cols: usize, w: f32, body: RectF, scroll: f32) -> RectF {
    RectF {
        x: body.x + (i % cols) as f32 * (w + GAP),
        y: body.y + (i / cols) as f32 * (TILE_H + GAP) - scroll,
        w,
        h: TILE_H,
    }
}

fn draw_tile(p: &mut Painter, r: RectF, name: &str, target: &str) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let icon = RectF { x: r.x + (r.w - ICON) / 2.0, y: r.y + 12.0, w: ICON, h: ICON };
    match crate::ui::app_icons::get(target) {
        Some(bmp) => p.scaled_image(&bmp, icon),
        None => p.icon(GLYPH_APPS, icon, 22.0, theme.subtext),
    }
    let st = TextStyle { size: 10.5, weight: 500, color: theme.text, align: Align::Center, ellipsis: true, ..TextStyle::default() };
    p.text(name, RectF { x: r.x + 4.0, y: r.y + 12.0 + ICON + 8.0, w: r.w - 8.0, h: LABEL_H }, &st);
}

fn draw_add_tile(p: &mut Painter, r: RectF) {
    let theme = p.theme.clone();
    p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
    let icon = RectF { x: r.x + (r.w - ICON) / 2.0, y: r.y + 12.0, w: ICON, h: ICON };
    p.icon(GLYPH_ADD, icon, 22.0, theme.accent);
    let st = TextStyle { size: 10.5, weight: 500, color: theme.text, align: Align::Center, ellipsis: true, ..TextStyle::default() };
    p.text(&tr("Add app"), RectF { x: r.x + 4.0, y: r.y + 12.0 + ICON + 8.0, w: r.w - 8.0, h: LABEL_H }, &st);
}

impl LauncherPanel {
    fn columns(&self, w: f32) -> usize {
        (((w + GAP) / (TILE_W + GAP)).floor() as usize).clamp(1, 7)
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
        } else {
            let all_w = button_width(p, &tr("All apps"));
            button_at(p, add_x - GAP - all_w, y, all_w, &tr("All apps"), GLYPH_APPS, hits, Action::Launcher(LauncherAction::AllApps));
        }
    }

    fn draw_grid(&mut self, p: &mut Painter, body: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        if self.apps.is_empty() {
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(&tr("No apps yet"), RectF { y: body.y + body.h / 2.0 - 42.0, h: 20.0, ..body }, &st);
            let w = 150.0;
            let r = RectF { x: body.x + (body.w - w) / 2.0, y: body.y + body.h / 2.0 - 12.0, w, h: 34.0 };
            p.round_rect(r, 17.0, faint(theme.text, 0x1A));
            p.icon(GLYPH_ADD, RectF { x: r.x + 14.0, w: 14.0, ..r }, 12.0, theme.accent);
            let bs = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
            p.text(&tr("Add app"), RectF { x: r.x + 34.0, w: w - 44.0, ..r }, &bs);
            hits.push(HitRegion { rect: r, action: Action::Launcher(LauncherAction::Add), drag: false });
            return;
        }
        let cols = self.columns(body.w);
        let w = (body.w - GAP * (cols - 1) as f32) / cols as f32;
        let n = self.apps.len() + 1;
        let rows = n.div_ceil(cols);
        let content = rows as f32 * (TILE_H + GAP) - GAP;
        self.scroll = self.scroll.clamp(0.0, (content - body.h).max(0.0));
        crate::ui::scroll::report(body, self.scroll, content, false, WHEEL_STEP);
        p.push_clip(body);
        for i in 0..n {
            let r = tile_at(i, cols, w, body, self.scroll);
            let Some(shown) = seen(r, body) else { continue };
            if i == self.apps.len() {
                draw_add_tile(p, r);
                hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Add), drag: false });
            } else {
                let app = &self.apps[i];
                draw_tile(p, r, &app.name, &app.target);
                hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Open(i)), drag: false });
                let x = RectF { x: r.x + r.w - 22.0, y: r.y + 4.0, w: 18.0, h: 18.0 };
                p.round_rect(x, 9.0, faint(theme.text, 0x28));
                p.icon(GLYPH_CLOSE, x, 8.0, theme.subtext);
                if let Some(visible) = seen(x, body) {
                    hits.push(HitRegion { rect: visible, action: Action::Launcher(LauncherAction::Remove(i)), drag: false });
                }
            }
        }
        p.pop_clip();
    }

    fn draw_all(&mut self, p: &mut Painter, body: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let hint = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
        p.text(&tr("Click to add"), RectF { h: HINT_H, ..body }, &hint);
        let grid = RectF { y: body.y + HINT_H, h: body.h - HINT_H, ..body };
        if grid.h <= 0.0 {
            return;
        }
        if self.all.is_empty() {
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            let words = if self.loading { tr("Looking for apps on this PC\u{2026}") } else { tr("No apps found") };
            p.text(words, RectF { y: grid.y + grid.h / 2.0 - 10.0, h: 20.0, ..grid }, &st);
            return;
        }
        let cols = self.columns(grid.w);
        let w = (grid.w - GAP * (cols - 1) as f32) / cols as f32;
        let rows = self.all.len().div_ceil(cols);
        let content = rows as f32 * (TILE_H + GAP) - GAP;
        self.scroll = self.scroll.clamp(0.0, (content - grid.h).max(0.0));
        crate::ui::scroll::report(grid, self.scroll, content, false, WHEEL_STEP);
        p.push_clip(grid);
        for i in 0..self.all.len() {
            let r = tile_at(i, cols, w, grid, self.scroll);
            let Some(shown) = seen(r, grid) else { continue };
            let (name, id) = &self.all[i];
            let target = installed_target(id);
            draw_tile(p, r, name, &target);
            hits.push(HitRegion { rect: shown, action: Action::Launcher(LauncherAction::Pick(i)), drag: false });
        }
        p.pop_clip();
    }
}

impl Panel for LauncherPanel {
    fn id(&self) -> PanelId {
        PanelId::Apps
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.file.is_none() {
            self.load(data_dir().join("apps.json"));
        }
        if !self.apps.is_empty() {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.show_all = false;
        self.scroll = 0.0;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw_header(p, area, hits);
        let body = RectF { y: area.y + HEADER_H, h: area.h - HEADER_H, ..area };
        self.body = body;
        if self.show_all {
            self.draw_all(p, body, hits);
        } else {
            self.draw_grid(p, body, hits);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Launcher(a) = a else { return false };
        match a {
            LauncherAction::Add => choose(ctx.tx.clone()),
            LauncherAction::AllApps => {
                self.show_all = true;
                self.scroll = 0.0;
                if self.all.is_empty() && !self.loading {
                    self.loading = true;
                    all_apps(ctx.tx.clone());
                }
            }
            LauncherAction::Back => {
                self.show_all = false;
                self.scroll = 0.0;
            }
            LauncherAction::Open(i) => {
                if let Some(app) = self.apps.get(*i) {
                    if launch(&app.target) {
                        ctx.tx.send(AppEvent::CloseIsland);
                    } else {
                        log::debug("launcher: the app did not start");
                    }
                }
            }
            LauncherAction::Remove(i) => self.remove(*i),
            LauncherAction::Pick(i) => {
                if let Some((name, id)) = self.all.get(*i) {
                    let app = LauncherApp { name: name.chars().take(32).collect(), target: installed_target(id) };
                    if self.add(app) {
                        crate::ui::app_icons::start(ctx.tx.clone());
                    }
                    self.show_all = false;
                    self.scroll = 0.0;
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Launcher(News::Picked(app)) => {
                if self.add(app.clone()) {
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

    #[test]
    fn added_apps_are_kept_and_duplicates_are_left_out() {
        let file = kept::test_file("launcher-keep");
        let app = LauncherApp { name: "Notepad".into(), target: r"C:\Windows\System32\notepad.exe".into() };
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        assert!(p.add(app.clone()));
        assert!(!p.add(app.clone()), "same target twice");
        assert!(!p.add(LauncherApp { name: "Web".into(), target: "https://example.com/".into() }), "not an app");
        drop(p);
        let p = panel("launcher-keep");
        assert_eq!(p.apps, [app]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn removing_takes_an_app_away_for_good() {
        let file = kept::test_file("launcher-remove");
        let mut p = LauncherPanel::new();
        p.load(file.clone());
        p.add(LauncherApp { name: "A".into(), target: r"C:\A\a.exe".into() });
        p.add(LauncherApp { name: "B".into(), target: r"C:\B\b.exe".into() });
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
        let cols = p.columns(body.w);
        assert!((3..=7).contains(&cols));
        let w = (body.w - GAP * (cols - 1) as f32) / cols as f32;
        for i in 0..12 {
            let r = tile_at(i, cols, w, body, 0.0);
            assert!(r.x >= 0.0 && r.x + r.w <= body.w + 0.01);
        }
    }
}
