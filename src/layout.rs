//! Binary split tree that arranges panes inside a tab.

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn grow(&self, d: f32) -> Rect {
        Rect { x: self.x - d, y: self.y - d, w: self.w + 2.0 * d, h: self.h + 2.0 * d }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf(usize),
    /// `side == true` places `a` left of `b`; otherwise `a` is above `b`.
    Split { side: bool, ratio: f32, a: Box<Node>, b: Box<Node> },
}

#[derive(Clone, Debug)]
pub struct Divider {
    pub rect: Rect,
    pub parent: Rect,
    pub side: bool,
    /// Path from the root to the split node (false = a, true = b).
    pub path: Vec<bool>,
}

impl Node {
    pub fn layout(
        &self,
        r: Rect,
        gap: f32,
        panes: &mut Vec<(usize, Rect)>,
        dividers: &mut Vec<Divider>,
        path: &mut Vec<bool>,
    ) {
        match self {
            Node::Leaf(id) => panes.push((*id, r)),
            Node::Split { side, ratio, a, b } => {
                let (ra, rd, rb) = if *side {
                    let wa = ((r.w - gap) * ratio).round();
                    (
                        Rect { x: r.x, y: r.y, w: wa, h: r.h },
                        Rect { x: r.x + wa, y: r.y, w: gap, h: r.h },
                        Rect { x: r.x + wa + gap, y: r.y, w: r.w - wa - gap, h: r.h },
                    )
                } else {
                    let ha = ((r.h - gap) * ratio).round();
                    (
                        Rect { x: r.x, y: r.y, w: r.w, h: ha },
                        Rect { x: r.x, y: r.y + ha, w: r.w, h: gap },
                        Rect { x: r.x, y: r.y + ha + gap, w: r.w, h: r.h - ha - gap },
                    )
                };
                dividers.push(Divider { rect: rd, parent: r, side: *side, path: path.clone() });
                path.push(false);
                a.layout(ra, gap, panes, dividers, path);
                path.pop();
                path.push(true);
                b.layout(rb, gap, panes, dividers, path);
                path.pop();
            }
        }
    }

    /// Replace leaf `target` with a split holding `target` and `new`.
    pub fn split(&mut self, target: usize, new: usize, side: bool) -> bool {
        match self {
            Node::Leaf(id) if *id == target => {
                *self = Node::Split {
                    side,
                    ratio: 0.5,
                    a: Box::new(Node::Leaf(target)),
                    b: Box::new(Node::Leaf(new)),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.split(target, new, side) || b.split(target, new, side),
        }
    }

    /// Remove leaf `target`, collapsing its parent. `None` if the tree is now empty.
    pub fn remove(self, target: usize) -> Option<Node> {
        match self {
            Node::Leaf(id) if id == target => None,
            Node::Leaf(_) => Some(self),
            Node::Split { side, ratio, a, b } => match (a.remove(target), b.remove(target)) {
                (Some(a), Some(b)) => {
                    Some(Node::Split { side, ratio, a: Box::new(a), b: Box::new(b) })
                }
                (Some(n), None) | (None, Some(n)) => Some(n),
                (None, None) => None,
            },
        }
    }

    /// The panes, in reading order.
    pub fn leaves(&self) -> Vec<usize> {
        match self {
            Node::Leaf(id) => vec![*id],
            Node::Split { a, b, .. } => [a.leaves(), b.leaves()].concat(),
        }
    }

    /// Make panes `one` and `other` change places.
    pub fn swap(&mut self, one: usize, other: usize) {
        match self {
            Node::Leaf(id) if *id == one => *id = other,
            Node::Leaf(id) if *id == other => *id = one,
            Node::Leaf(_) => {}
            Node::Split { a, b, .. } => {
                a.swap(one, other);
                b.swap(one, other);
            }
        }
    }

    pub fn set_ratio(&mut self, path: &[bool], new_ratio: f32) {
        if let Node::Split { ratio, a, b, .. } = self {
            match path.split_first() {
                None => *ratio = new_ratio.clamp(0.1, 0.9),
                Some((false, rest)) => a.set_ratio(rest, new_ratio),
                Some((true, rest)) => b.set_ratio(rest, new_ratio),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_remove() {
        let mut root = Node::Leaf(1);
        assert!(root.split(1, 2, true));
        assert!(root.split(2, 3, false));
        let (mut panes, mut divs) = (vec![], vec![]);
        let area = Rect { x: 0.0, y: 0.0, w: 101.0, h: 51.0 };
        root.layout(area, 1.0, &mut panes, &mut divs, &mut vec![]);
        assert_eq!(panes.len(), 3);
        assert_eq!(divs.len(), 2);
        assert_eq!(panes[0].1, Rect { x: 0.0, y: 0.0, w: 50.0, h: 51.0 });
        assert_eq!(panes[2].1, Rect { x: 51.0, y: 26.0, w: 50.0, h: 25.0 });

        let root = root.remove(2).unwrap();
        let mut panes = vec![];
        root.layout(area, 1.0, &mut panes, &mut vec![], &mut vec![]);
        assert_eq!(panes.iter().map(|p| p.0).collect::<Vec<_>>(), vec![1, 3]);

        // Panes change places without the splits changing.
        let mut tree = Node::Leaf(1);
        tree.split(1, 2, true);
        tree.split(2, 3, false);
        assert_eq!(tree.leaves(), [1, 2, 3]);
        let before = tree.clone();
        tree.swap(1, 3);
        assert_eq!(tree.leaves(), [3, 2, 1]);
        tree.swap(3, 1);
        assert_eq!(tree, before);
        tree.swap(2, 9);
        assert_eq!(tree.leaves(), [1, 9, 3]);
        assert!(root.remove(1).unwrap().remove(3).is_none());
    }
}
