//! The tab bar: full-width tabs with close buttons, shortcut hints, activity
//! indicators and a new-tab button. Geometry and hit-testing live here so the
//! window code and the headless snapshot draw exactly the same thing.

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// Bar height in points.
pub const HEIGHT_PT: f32 = 28.0;
/// Width of the title bar's traffic-light zone, in points.
pub const TITLEBAR_INSET_PT: f32 = 78.0;

pub struct TabInfo<'a> {
    pub title: &'a str,
    /// New output arrived while the tab was in the background.
    pub activity: bool,
    /// The bell rang while the tab was in the background.
    pub bell: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    /// Empty bar space (beside the window buttons): drags the window.
    Empty,
    Tab(usize),
    Close(usize),
    NewTab,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub bar: Rect,
    pub count: usize,
    /// Space kept clear on the left for the window's traffic lights.
    inset: f32,
    tab_w: f32,
    scale: f32,
}

impl Geometry {
    pub fn new(bar: Rect, count: usize, scale: f32, inset: f32) -> Geometry {
        let plus_w = bar.h;
        let tab_w = ((bar.w - inset - plus_w) / count.max(1) as f32).max(1.0);
        Geometry { bar, count, inset, tab_w, scale }
    }

    pub fn tab(&self, i: usize) -> Rect {
        let left = self.bar.x + self.inset;
        let x0 = (left + i as f32 * self.tab_w).round();
        let x1 = (left + (i + 1) as f32 * self.tab_w).round();
        Rect { x: x0, y: self.bar.y, w: x1 - x0, h: self.bar.h }
    }

    fn close_button(&self, i: usize) -> Rect {
        let tab = self.tab(i);
        let size = (16.0 * self.scale).round();
        Rect {
            x: tab.x + (8.0 * self.scale).round(),
            y: (tab.y + (tab.h - size) / 2.0).round(),
            w: size,
            h: size,
        }
    }

    fn new_tab_button(&self) -> Rect {
        let x = self.tab(self.count.max(1) - 1);
        Rect { x: x.x + x.w, y: self.bar.y, w: self.bar.x + self.bar.w - (x.x + x.w), h: self.bar.h }
    }

    /// Index of the tab slot under `x`, clamped (used while dragging a tab).
    pub fn slot_at(&self, x: f32) -> usize {
        (((x - self.bar.x - self.inset) / self.tab_w).floor().max(0.0) as usize)
            .min(self.count.saturating_sub(1))
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if !self.bar.contains(x, y) {
            return None;
        }
        if x < self.bar.x + self.inset {
            return Some(Hit::Empty);
        }
        if self.new_tab_button().contains(x, y) {
            return Some(Hit::NewTab);
        }
        let i = self.slot_at(x);
        if self.close_button(i).grow(2.0 * self.scale).contains(x, y) {
            Some(Hit::Close(i))
        } else {
            Some(Hit::Tab(i))
        }
    }
}

/// Draw the bar. `at_bottom` flips which edge borders the terminal.
pub fn draw(
    gpu: &mut Gpu,
    out: &mut Vec<Inst>,
    geo: &Geometry,
    tabs: &[TabInfo],
    active: usize,
    hover: Option<Hit>,
    at_bottom: bool,
) {
    let t = gpu.config.theme.clone();
    let s = geo.scale;
    let line = s.round().max(1.0);
    let bar_bg = t.tab_bar();
    let hover_bg = mix(bar_bg, t.bg, 0.5);
    let dim = mix(t.tab_inactive_fg(), bar_bg, 0.35);
    let center_y = geo.bar.y + geo.bar.h / 2.0;

    gpu.rect(out, geo.bar, theme::rgba(bar_bg, 1.0));
    // The edge shared with the terminal; the active tab breaks through it.
    let edge_y = if at_bottom { geo.bar.y } else { geo.bar.y + geo.bar.h - line };
    gpu.rect(out, Rect { y: edge_y, h: line, ..geo.bar }, theme::rgba(t.divider(), 1.0));

    for (i, tab) in tabs.iter().enumerate() {
        let r = geo.tab(i);
        let is_active = i == active;
        let hovered = matches!(hover, Some(Hit::Tab(h) | Hit::Close(h)) if h == i);
        if is_active {
            gpu.rect(out, r, theme::rgba(t.bg, 1.0));
        } else if hovered {
            gpu.rect(out, Rect { h: r.h - line, y: if at_bottom { r.y + line } else { r.y }, ..r }, theme::rgba(hover_bg, 1.0));
        }
        // Separators: right edge, plus a left one where the inset begins.
        if i == 0 && geo.inset > 0.0 {
            gpu.rect(out, Rect { w: line, ..r }, theme::rgba(t.divider(), 1.0));
        }
        let sep = Rect { x: r.x + r.w - line, w: line, ..r };
        gpu.rect(out, sep, theme::rgba(t.divider(), 1.0));

        let fg = if is_active { t.fg } else { t.tab_inactive_fg() };
        let close = geo.close_button(i);
        let glyph_at = |gpu: &mut Gpu, out: &mut Vec<Inst>, text: &str, color| {
            let w = gpu.ui_text_width(text);
            gpu.ui_text(out, text, close.x + (close.w - w) / 2.0, center_y, close.w, theme::rgba(color, 1.0));
        };
        if hovered {
            if hover == Some(Hit::Close(i)) {
                gpu.rect(out, close, theme::rgba(mix(hover_bg, t.fg, 0.22), 1.0));
            }
            glyph_at(gpu, out, "×", fg);
        } else if tab.bell && !is_active {
            glyph_at(gpu, out, "●", t.ansi[3]);
        } else if tab.activity && !is_active {
            glyph_at(gpu, out, "●", t.accent());
        }

        // Shortcut hint on the right, when there is room for it.
        let side = close.x - r.x + close.w + (6.0 * s).round();
        let mut right = side;
        if i < 9 && r.w > 150.0 * s {
            let hint = format!("⌘{}", i + 1);
            let w = gpu.ui_text_width(&hint);
            let x = r.x + r.w - (10.0 * s).round() - w;
            gpu.ui_text(out, &hint, x, center_y, w + 1.0, theme::rgba(dim, 1.0));
            right = right.max(w + (16.0 * s).round());
        }

        // Title, centred in the tab but never under the buttons.
        let room = (r.w - side - right).max(0.0);
        let title_w = gpu.ui_text_width(tab.title).min(room);
        let centered = r.x + (r.w - title_w) / 2.0;
        let x = centered.clamp(r.x + side, (r.x + r.w - right - title_w).max(r.x + side));
        gpu.ui_text(out, tab.title, x, center_y, room, theme::rgba(fg, 1.0));
    }

    let plus = geo.new_tab_button();
    if hover == Some(Hit::NewTab) {
        gpu.rect(out, Rect { h: plus.h - line, y: if at_bottom { plus.y + line } else { plus.y }, ..plus }, theme::rgba(hover_bg, 1.0));
    }
    let w = gpu.ui_text_width("+");
    gpu.ui_text(out, "+", plus.x + (plus.w - w) / 2.0, center_y, plus.w, theme::rgba(t.tab_inactive_fg(), 1.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing() {
        let bar = Rect { x: 0.0, y: 0.0, w: 1056.0, h: 56.0 };
        let geo = Geometry::new(bar, 4, 2.0, 0.0);
        // 1000px for four tabs, 56px for the new-tab button.
        assert_eq!(geo.tab(1), Rect { x: 250.0, y: 0.0, w: 250.0, h: 56.0 });
        assert_eq!(geo.hit(300.0, 60.0), None);
        assert_eq!(geo.hit(400.0, 20.0), Some(Hit::Tab(1)));
        assert_eq!(geo.hit(250.0 + 30.0, 28.0), Some(Hit::Close(1)));
        assert_eq!(geo.hit(1030.0, 28.0), Some(Hit::NewTab));
        assert_eq!(geo.slot_at(-50.0), 0);
        assert_eq!(geo.slot_at(5000.0), 3);

        // Title-bar mode keeps the traffic-light zone clear.
        let geo = Geometry::new(bar, 4, 2.0, 200.0);
        assert_eq!(geo.tab(0), Rect { x: 200.0, y: 0.0, w: 200.0, h: 56.0 });
        assert_eq!(geo.hit(100.0, 28.0), Some(Hit::Empty));
        assert_eq!(geo.hit(300.0, 28.0), Some(Hit::Tab(0)));
        assert_eq!(geo.slot_at(100.0), 0);
    }
}
