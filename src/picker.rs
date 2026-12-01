//! The profile picker (Cmd+O): a list of profiles over the window, to open
//! a tab, window or split with one, or to switch the current pane to it.

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// What to do with the chosen profile.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Use {
    NewTab,
    NewWindow,
    SplitRight,
    SplitDown,
    CurrentPane,
}

pub struct Picker {
    pub selected: usize,
    pub hover: Option<usize>,
}

pub struct Row<'a> {
    pub name: &'a str,
    /// The profile new tabs and windows use.
    pub default: bool,
    /// The profile of the focused pane.
    pub current: bool,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub panel: Rect,
    count: usize,
    header: f32,
    row_h: f32,
    scale: f32,
}

const HINT: &str = "↩ Tab    ⇧↩ Window    ⌘↩ Split    ⌥↩ This Pane";

impl Geometry {
    pub fn new(width: f32, height: f32, count: usize, scale: f32) -> Geometry {
        let row_h = (30.0 * scale).round();
        let header = (34.0 * scale).round();
        let footer = (30.0 * scale).round();
        let w = (420.0 * scale).round().min(width - 24.0 * scale).max(1.0);
        // Show as many rows as fit; the rest are reached with the keyboard.
        let room = ((height * 0.8 - header - footer) / row_h).floor().max(1.0) as usize;
        let count = count.min(room);
        let h = header + count as f32 * row_h + footer;
        let panel = Rect { x: ((width - w) / 2.0).round(), y: (height * 0.14).round(), w, h };
        Geometry { panel, count, header, row_h, scale }
    }

    /// Index of the first row shown when `selected` must stay in view.
    fn first(&self, selected: usize) -> usize {
        (selected + 1).saturating_sub(self.count)
    }

    fn row(&self, slot: usize) -> Rect {
        Rect {
            x: self.panel.x,
            y: self.panel.y + self.header + slot as f32 * self.row_h,
            w: self.panel.w,
            h: self.row_h,
        }
    }

    /// The profile index under a point, given the selected row.
    pub fn hit(&self, x: f32, y: f32, selected: usize) -> Option<usize> {
        (0..self.count).find(|slot| self.row(*slot).contains(x, y)).map(|slot| slot + self.first(selected))
    }
}

pub fn draw(gpu: &mut Gpu, out: &mut Vec<Inst>, geo: &Geometry, rows: &[Row], picker: &Picker) {
    let t = gpu.config.theme.clone();
    let s = geo.scale;
    let line = s.round().max(1.0);
    let bg = t.tab_bar();
    let dim = t.tab_inactive_fg();
    let pad = (14.0 * s).round();
    let panel = geo.panel;

    gpu.rect(out, panel.grow(line), theme::rgba(t.divider(), 1.0));
    gpu.rect(out, panel, theme::rgba(bg, 1.0));
    gpu.ui_text(out, "Profiles", panel.x + pad, panel.y + geo.header / 2.0, panel.w - 2.0 * pad, theme::rgba(dim, 1.0));
    gpu.rect(out, Rect { y: panel.y + geo.header - line, h: line, ..panel }, theme::rgba(t.divider(), 1.0));

    let first = geo.first(picker.selected);
    for slot in 0..geo.count {
        let index = first + slot;
        let Some(row) = rows.get(index) else { break };
        let r = geo.row(slot);
        let center = r.y + r.h / 2.0;
        if index == picker.selected {
            gpu.rect(out, r, theme::rgba(mix(bg, t.accent(), 0.45), 1.0));
        } else if picker.hover == Some(index) {
            gpu.rect(out, r, theme::rgba(mix(bg, t.fg, 0.1), 1.0));
        }
        // Number keys pick the first nine.
        if index < 9 {
            let key = (index + 1).to_string();
            gpu.ui_text(out, &key, r.x + pad, center, pad * 2.0, theme::rgba(dim, 1.0));
        }
        let note = match (row.current, row.default) {
            (true, true) => "this pane · default",
            (true, false) => "this pane",
            (false, true) => "default",
            (false, false) => "",
        };
        let note_w = gpu.ui_text_width(note);
        let note_x = r.x + r.w - pad - note_w;
        gpu.ui_text(out, note, note_x, center, note_w + 1.0, theme::rgba(dim, 1.0));
        let name_x = r.x + pad + (22.0 * s).round();
        gpu.ui_text(out, row.name, name_x, center, (note_x - pad - name_x).max(0.0), theme::rgba(t.fg, 1.0));
    }

    let footer_y = panel.y + geo.header + geo.count as f32 * geo.row_h;
    gpu.rect(out, Rect { y: footer_y, h: line, ..panel }, theme::rgba(t.divider(), 1.0));
    let center = footer_y + (panel.y + panel.h - footer_y) / 2.0;
    gpu.ui_text(out, HINT, panel.x + pad, center, panel.w - 2.0 * pad, theme::rgba(dim, 1.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_and_scrolling() {
        let geo = Geometry::new(2000.0, 1200.0, 3, 2.0);
        assert_eq!(geo.panel, Rect { x: 580.0, y: 168.0, w: 840.0, h: 68.0 + 180.0 + 60.0 });
        assert_eq!(geo.hit(600.0, 180.0, 0), None);
        assert_eq!(geo.hit(600.0, 240.0, 0), Some(0));
        assert_eq!(geo.hit(600.0, 400.0, 0), Some(2));
        assert_eq!(geo.hit(600.0, 430.0, 0), None);
        assert_eq!(geo.hit(100.0, 240.0, 0), None);

        // A short window shows fewer rows and follows the selection.
        let geo = Geometry::new(2000.0, 400.0, 10, 2.0);
        assert_eq!(geo.count, 3);
        assert_eq!(geo.first(1), 0);
        assert_eq!(geo.first(7), 5);
        let top = geo.row(0);
        assert_eq!(geo.hit(top.x + 5.0, top.y + 5.0, 7), Some(5));
    }
}
