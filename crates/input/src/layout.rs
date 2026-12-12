//! Desktop geometry: which edge leads to which device, where the pointer
//! enters the other desktop, and the controller-side virtual cursor that
//! decides when control returns.
//!
//! A neighbour is attached to an edge of the *whole* desktop (the bounding
//! box of all monitors), like Input Leap. Only monitors that touch that outer
//! line get a barrier.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    fn right(&self) -> i32 {
        self.x + self.w
    }
    fn bottom(&self) -> i32 {
        self.y + self.h
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x as f32
            && x < self.right() as f32
            && y >= self.y as f32
            && y < self.bottom() as f32
    }
    fn clamp(&self, x: f32, y: f32) -> (f32, f32) {
        (
            x.clamp(self.x as f32, (self.right() - 1) as f32),
            y.clamp(self.y as f32, (self.bottom() - 1) as f32),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
    const fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

impl std::str::FromStr for Edge {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top" | "up" | "above" => Ok(Self::Top),
            "bottom" | "down" | "below" => Ok(Self::Bottom),
            _ => Err(format!("unknown edge {s:?} (left, right, top, bottom)")),
        }
    }
}

/// A pointer barrier: a horizontal or vertical line segment, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    pub edge: Edge,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Desktop {
    pub monitors: Vec<Rect>,
}

impl Desktop {
    pub fn new(monitors: Vec<Rect>) -> Self {
        Self { monitors }
    }

    pub fn is_empty(&self) -> bool {
        self.monitors.iter().all(|m| m.w <= 0 || m.h <= 0)
    }

    pub fn bounds(&self) -> Option<Rect> {
        let mut it = self.monitors.iter().filter(|m| m.w > 0 && m.h > 0);
        let first = *it.next()?;
        let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.right(), first.bottom());
        for m in it {
            x0 = x0.min(m.x);
            y0 = y0.min(m.y);
            x1 = x1.max(m.right());
            y1 = y1.max(m.bottom());
        }
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Monitors touching the outer line of `edge`.
    fn edge_monitors(&self, edge: Edge) -> impl Iterator<Item = &Rect> {
        let b = self.bounds();
        self.monitors.iter().filter(move |m| {
            b.is_some_and(|b| match edge {
                Edge::Left => m.x == b.x,
                Edge::Right => m.right() == b.right(),
                Edge::Top => m.y == b.y,
                Edge::Bottom => m.bottom() == b.bottom(),
            })
        })
    }

    /// Barriers for an edge, in the convention of the InputCapture portal:
    /// the barrier sits on the outer pixel line of the monitor (right/bottom
    /// barriers at `x + w` / `y + h`).
    pub fn barriers(&self, edge: Edge) -> Vec<Barrier> {
        self.edge_monitors(edge)
            .map(|m| match edge {
                Edge::Left => Barrier {
                    edge,
                    x1: m.x,
                    y1: m.y,
                    x2: m.x,
                    y2: m.bottom() - 1,
                },
                Edge::Right => Barrier {
                    edge,
                    x1: m.right(),
                    y1: m.y,
                    x2: m.right(),
                    y2: m.bottom() - 1,
                },
                Edge::Top => Barrier {
                    edge,
                    x1: m.x,
                    y1: m.y,
                    x2: m.right() - 1,
                    y2: m.y,
                },
                Edge::Bottom => Barrier {
                    edge,
                    x1: m.x,
                    y1: m.bottom(),
                    x2: m.right() - 1,
                    y2: m.bottom(),
                },
            })
            .collect()
    }

    /// True if a cursor at `(x, y)` sits on the outer line of `edge`, at a
    /// spot that belongs to an edge monitor. Used where there is no
    /// compositor barrier (Windows), with a 1-pixel tolerance.
    pub fn at_edge(&self, edge: Edge, x: f32, y: f32) -> bool {
        self.edge_monitors(edge).any(|m| match edge {
            Edge::Left => x <= m.x as f32 && y >= m.y as f32 && y < m.bottom() as f32,
            Edge::Right => x >= (m.right() - 1) as f32 && y >= m.y as f32 && y < m.bottom() as f32,
            Edge::Top => y <= m.y as f32 && x >= m.x as f32 && x < m.right() as f32,
            Edge::Bottom => y >= (m.bottom() - 1) as f32 && x >= m.x as f32 && x < m.right() as f32,
        })
    }

    /// Position along `edge` as a fraction 0..1 of the desktop's extent.
    pub fn fraction(&self, edge: Edge, x: f32, y: f32) -> f32 {
        let Some(b) = self.bounds() else { return 0.5 };
        let f = if edge.horizontal() {
            (y - b.y as f32) / b.h.max(1) as f32
        } else {
            (x - b.x as f32) / b.w.max(1) as f32
        };
        f.clamp(0.0, 1.0)
    }

    /// The point just inside `edge` at `fraction` along it, snapped onto a
    /// monitor that touches that edge.
    pub fn point_on_edge(&self, edge: Edge, fraction: f32) -> (f32, f32) {
        let Some(b) = self.bounds() else {
            return (0.0, 0.0);
        };
        let f = fraction.clamp(0.0, 1.0);
        let along_x = b.x as f32 + f * (b.w - 1).max(0) as f32;
        let along_y = b.y as f32 + f * (b.h - 1).max(0) as f32;
        let (x, y) = match edge {
            Edge::Left => (b.x as f32 + 1.0, along_y),
            Edge::Right => ((b.right() - 2) as f32, along_y),
            Edge::Top => (along_x, b.y as f32 + 1.0),
            Edge::Bottom => (along_x, (b.bottom() - 2) as f32),
        };
        self.snap(x, y, self.edge_monitors(edge).copied().collect())
    }

    /// Clamp a point onto the nearest monitor (the union of monitors may
    /// have holes and ragged edges).
    pub fn clamp(&self, x: f32, y: f32) -> (f32, f32) {
        self.snap(x, y, self.monitors.clone())
    }

    fn snap(&self, x: f32, y: f32, candidates: Vec<Rect>) -> (f32, f32) {
        if candidates.iter().any(|m| m.contains(x, y)) {
            return (x, y);
        }
        candidates
            .iter()
            .filter(|m| m.w > 0 && m.h > 0)
            .map(|m| m.clamp(x, y))
            .min_by(|a, b| {
                let da = (a.0 - x).powi(2) + (a.1 - y).powi(2);
                let db = (b.0 - x).powi(2) + (b.1 - y).powi(2);
                da.total_cmp(&db)
            })
            .unwrap_or((x, y))
    }
}

/// Outcome of moving the virtual cursor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Moved {
        x: f32,
        y: f32,
    },
    /// The pointer was pushed out through the return edge; `fraction` is
    /// the position along that edge.
    Leave {
        fraction: f32,
    },
}

/// Controller-side model of the pointer on the controlled desktop.
///
/// Absolute positions are computed here (not on the controlled side) so
/// pointer acceleration there cannot cause drift, and so the controller
/// alone decides when control comes back.
#[derive(Debug, Clone)]
pub struct VirtualCursor {
    desktop: Desktop,
    /// Edge of the *controlled* desktop that leads back to us.
    return_edge: Edge,
    x: f32,
    y: f32,
}

impl VirtualCursor {
    /// Enter `desktop` through its `entry_edge` (the edge facing us) at
    /// `fraction` along it.
    pub fn enter(desktop: Desktop, entry_edge: Edge, fraction: f32) -> Self {
        let (x, y) = desktop.point_on_edge(entry_edge, fraction);
        Self {
            desktop,
            return_edge: entry_edge,
            x,
            y,
        }
    }

    pub fn position(&self) -> (f32, f32) {
        (self.x, self.y)
    }

    pub fn apply(&mut self, dx: f32, dy: f32) -> Step {
        let (nx, ny) = (self.x + dx, self.y + dy);
        let Some(b) = self.desktop.bounds() else {
            return Step::Leave { fraction: 0.5 };
        };
        let beyond = match self.return_edge {
            Edge::Left => nx < b.x as f32,
            Edge::Right => nx >= b.right() as f32,
            Edge::Top => ny < b.y as f32,
            Edge::Bottom => ny >= b.bottom() as f32,
        };
        if beyond && self.desktop.at_edge(self.return_edge, self.x, self.y) {
            let fraction = self.desktop.fraction(self.return_edge, self.x, self.y);
            return Step::Leave { fraction };
        }
        let (cx, cy) = self.desktop.clamp(nx, ny);
        self.x = cx;
        self.y = cy;
        Step::Moved { x: cx, y: cy }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The user's laptop: Samsung 1920x1080 at (0,0), built-in at (1920,0).
    fn two_side_by_side() -> Desktop {
        Desktop::new(vec![
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
        ])
    }

    #[test]
    fn barriers_only_on_outer_monitors() {
        let d = two_side_by_side();
        assert_eq!(
            d.barriers(Edge::Right),
            vec![Barrier {
                edge: Edge::Right,
                x1: 3840,
                y1: 0,
                x2: 3840,
                y2: 1079
            }]
        );
        assert_eq!(d.barriers(Edge::Left)[0].x1, 0);
        assert_eq!(d.barriers(Edge::Top).len(), 2);
    }

    #[test]
    fn ragged_layout_has_edge_only_where_monitor_touches() {
        // A taller monitor on the left, a short one on the right placed lower.
        let d = Desktop::new(vec![
            Rect::new(0, 0, 2560, 1440),
            Rect::new(2560, 400, 1920, 1080),
        ]);
        assert_eq!(d.barriers(Edge::Right).len(), 1);
        assert!(d.at_edge(Edge::Right, 4479.0, 500.0));
        assert!(!d.at_edge(Edge::Right, 2559.0, 100.0)); // inner seam
        assert_eq!(d.barriers(Edge::Bottom).len(), 1); // only the right one reaches 1480
    }

    #[test]
    fn entry_point_scales_along_the_edge() {
        let peer = Desktop::new(vec![Rect::new(0, 0, 2560, 1440)]);
        let (x, y) = peer.point_on_edge(Edge::Left, 0.5);
        assert_eq!(x, 1.0);
        assert!((y - 719.5).abs() < 1.0);
        let local = two_side_by_side();
        let f = local.fraction(Edge::Right, 3840.0, 540.0);
        assert!((f - 0.5).abs() < 0.01);
    }

    #[test]
    fn virtual_cursor_moves_clamps_and_leaves() {
        let peer = Desktop::new(vec![Rect::new(0, 0, 1920, 1080)]);
        let mut c = VirtualCursor::enter(peer, Edge::Left, 0.25);
        let (x0, y0) = c.position();
        assert_eq!(x0, 1.0);
        assert!((y0 - 269.75).abs() < 0.5);
        assert_eq!(c.apply(100.0, 0.0), Step::Moved { x: 101.0, y: y0 });
        // far right is clamped, not leaving (return edge is left)
        assert!(matches!(c.apply(10_000.0, 0.0), Step::Moved { x, .. } if x == 1919.0));
        // top is clamped
        assert!(matches!(c.apply(0.0, -5000.0), Step::Moved { y, .. } if y == 0.0));
        // back to the left edge: first reach it, then push past it
        assert!(matches!(c.apply(-5000.0, 540.0), Step::Moved { x, .. } if x == 0.0));
        assert!(
            matches!(c.apply(-3.0, 0.0), Step::Leave { fraction } if (fraction - 0.5).abs() < 0.01)
        );
    }

    #[test]
    fn leaving_needs_to_be_at_the_edge_first() {
        // A big jump from the middle stops at the edge instead of leaving.
        let peer = Desktop::new(vec![Rect::new(0, 0, 1920, 1080)]);
        let mut c = VirtualCursor::enter(peer, Edge::Left, 0.5);
        c.apply(900.0, 0.0);
        assert!(matches!(c.apply(-2000.0, 0.0), Step::Moved { x, .. } if x == 0.0));
        assert!(matches!(c.apply(-1.0, 0.0), Step::Leave { .. }));
    }

    #[test]
    fn negative_coordinates_are_supported() {
        // Windows: a secondary monitor left of the primary has negative x.
        let d = Desktop::new(vec![
            Rect::new(-1920, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1080),
        ]);
        assert_eq!(d.bounds(), Some(Rect::new(-1920, 0, 3840, 1080)));
        assert_eq!(d.point_on_edge(Edge::Left, 0.0), (-1919.0, 0.0));
        assert!(d.at_edge(Edge::Left, -1920.0, 10.0));
    }

    #[test]
    fn edge_parses() {
        assert_eq!("Right".parse::<Edge>(), Ok(Edge::Right));
        assert_eq!("above".parse::<Edge>(), Ok(Edge::Top));
        assert!("diagonal".parse::<Edge>().is_err());
        assert_eq!(Edge::Left.opposite(), Edge::Right);
    }
}
