//! The toolbar's icons: drawn in one line weight on an 18-point square, so they match each other
//! whatever the fonts have.

use egui::epaint::PathShape;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2};

const SIDE: f32 = 18.0;
const LINE: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Open,
    Previous,
    Next,
    RotateLeft,
    RotateRight,
    ZoomOut,
    ZoomIn,
    /// A picture within its frame.
    Fit,
    Actual,
    Info,
    /// A picture over a row of thumbnails.
    Gallery,
    /// A screen on a stand, playing.
    Slideshow,
    Fullscreen,
}

impl Icon {
    /// Draw it in the middle of `rect`.
    pub fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        let origin = rect.center() - Vec2::splat(SIDE / 2.0);
        let at = |x: f32, y: f32| origin + Vec2::new(x, y);
        let stroke = Stroke::new(LINE, color);
        let line = |pts: &[(f32, f32)]| {
            painter.add(Shape::line(pts.iter().map(|p| at(p.0, p.1)).collect(), stroke));
        };
        let closed = |pts: &[(f32, f32)]| {
            painter.add(Shape::closed_line(pts.iter().map(|p| at(p.0, p.1)).collect(), stroke));
        };
        match self {
            Icon::Open => closed(&[(2.0, 4.0), (7.0, 4.0), (9.0, 6.0), (16.0, 6.0), (16.0, 15.0), (2.0, 15.0)]),
            Icon::Previous => line(&[(11.5, 4.0), (6.5, 9.0), (11.5, 14.0)]),
            Icon::Next => line(&[(6.5, 4.0), (11.5, 9.0), (6.5, 14.0)]),
            Icon::RotateRight | Icon::RotateLeft => {
                let flip = |p: Pos2| if self == Icon::RotateLeft { at(SIDE - p.x, p.y) } else { at(p.x, p.y) };
                let (arc, head) = clockwise_arrow();
                painter.add(Shape::Path(PathShape::line(arc.into_iter().map(flip).collect(), stroke)));
                painter.add(Shape::Path(PathShape::line(head.into_iter().map(flip).collect(), stroke)));
            }
            Icon::ZoomOut => line(&[(3.5, 9.0), (14.5, 9.0)]),
            Icon::ZoomIn => {
                line(&[(3.5, 9.0), (14.5, 9.0)]);
                line(&[(9.0, 3.5), (9.0, 14.5)]);
            }
            Icon::Fit => {
                closed(&[(1.5, 3.0), (16.5, 3.0), (16.5, 15.0), (1.5, 15.0)]);
                line(&[(3.5, 12.5), (7.0, 8.0), (9.5, 11.0), (11.5, 9.0), (14.5, 12.5)]);
            }
            Icon::Actual => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "1:1", egui::FontId::proportional(16.0), color);
            }
            Icon::Info => {
                painter.add(Shape::circle_stroke(at(9.0, 9.0), 7.25, stroke));
                painter.add(Shape::circle_filled(at(9.0, 5.7), 1.1, color));
                line(&[(9.0, 8.2), (9.0, 13.0)]);
            }
            Icon::Gallery => {
                closed(&[(2.0, 2.5), (16.0, 2.5), (16.0, 10.0), (2.0, 10.0)]);
                for x in [2.0, 7.25, 12.5] {
                    closed(&[(x, 12.5), (x + 3.5, 12.5), (x + 3.5, 16.0), (x, 16.0)]);
                }
            }
            Icon::Slideshow => {
                closed(&[(1.5, 2.5), (16.5, 2.5), (16.5, 12.5), (1.5, 12.5)]);
                painter.add(Shape::convex_polygon(vec![at(7.2, 4.8), at(11.8, 7.5), at(7.2, 10.2)], color, Stroke::NONE));
                line(&[(9.0, 12.5), (9.0, 16.0)]);
                line(&[(5.5, 16.0), (12.5, 16.0)]);
            }
            Icon::Fullscreen => {
                for (x, y, dx, dy) in [(2.5, 2.5, 4.0, 4.0), (15.5, 2.5, -4.0, 4.0), (15.5, 15.5, -4.0, -4.0), (2.5, 15.5, 4.0, -4.0)] {
                    line(&[(x + dx, y), (x, y), (x, y + dy)]);
                }
            }
        }
    }
}

/// Most of a circle, and the arrowhead where it ends (on the 18-point square).
fn clockwise_arrow() -> (Vec<Pos2>, Vec<Pos2>) {
    let (center, r) = (pos2(9.0, 9.5), 6.0);
    let on = |deg: f32| center + r * Vec2::angled(deg.to_radians());
    let (from, to) = (30.0_f32, 320.0_f32);
    let arc = (0..=28).map(|i| on(from + (to - from) * i as f32 / 28.0)).collect();
    let tip = on(to);
    let wing = |deg: f32| tip + 4.5 * Vec2::angled((to - 90.0 + deg).to_radians());
    (arc, vec![wing(-45.0), tip, wing(45.0)])
}
