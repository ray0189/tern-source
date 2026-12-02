//! Tern's icon set, drawn as vector strokes so it scales crisply and needs no image assets.
//! Every glyph is designed on a 16×16 grid and drawn into an arbitrary square.

use std::f32::consts::{PI, TAU};

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Back,
    Forward,
    Reload,
    Stop,
    Close,
    Plus,
    Shield,
    ShieldOff,
    Star,
    StarFilled,
    Library,
    Gear,
    Search,
    Globe,
    Spaces,
    Mask,
    Clock,
    Trash,
    Sun,
    Moon,
    Leaf,
    Dots,
    Check,
    Play,
    Download,
    Folder,
}

struct Grid {
    rect: Rect,
}

impl Grid {
    fn p(&self, x: f32, y: f32) -> Pos2 {
        let s = self.rect.width() / 16.0;
        pos2(self.rect.min.x + x * s, self.rect.min.y + y * s)
    }
    fn s(&self, v: f32) -> f32 {
        v * self.rect.width() / 16.0
    }
}

fn arc(center: Pos2, radius: f32, from: f32, to: f32, steps: usize) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let t = from + (to - from) * i as f32 / steps as f32;
            center + vec2(t.cos(), t.sin()) * radius
        })
        .collect()
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    let rect = Rect::from_center_size(rect.center(), vec2(side, side));
    let g = Grid { rect };
    let w = (side / 16.0 * 1.45).max(1.1);
    let st = Stroke::new(w, color);
    let line = |a: Pos2, b: Pos2| painter.line_segment([a, b], st);
    let poly = |pts: Vec<Pos2>| painter.add(Shape::line(pts, st));
    match icon {
        Icon::Back => {
            poly(vec![g.p(9.5, 3.5), g.p(5.0, 8.0), g.p(9.5, 12.5)]);
        },
        Icon::Forward => {
            poly(vec![g.p(6.5, 3.5), g.p(11.0, 8.0), g.p(6.5, 12.5)]);
        },
        Icon::Reload => {
            let c = g.p(8.0, 8.0);
            poly(arc(c, g.s(4.6), -PI * 0.35, PI * 1.45, 28));
            let tip = c + vec2((-PI * 0.35).cos(), (-PI * 0.35).sin()) * g.s(4.6);
            poly(vec![tip + vec2(-g.s(3.0), -g.s(0.4)), tip, tip + vec2(g.s(0.5), g.s(2.8))]);
        },
        Icon::Stop | Icon::Close => {
            line(g.p(4.5, 4.5), g.p(11.5, 11.5));
            line(g.p(11.5, 4.5), g.p(4.5, 11.5));
        },
        Icon::Plus => {
            line(g.p(8.0, 3.5), g.p(8.0, 12.5));
            line(g.p(3.5, 8.0), g.p(12.5, 8.0));
        },
        Icon::Shield | Icon::ShieldOff => {
            let pts = vec![
                g.p(8.0, 2.2),
                g.p(13.0, 4.0),
                g.p(12.6, 8.6),
                g.p(10.8, 11.6),
                g.p(8.0, 13.8),
                g.p(5.2, 11.6),
                g.p(3.4, 8.6),
                g.p(3.0, 4.0),
            ];
            painter.add(Shape::closed_line(pts, st));
            if icon == Icon::Shield {
                poly(vec![g.p(5.8, 8.0), g.p(7.4, 9.6), g.p(10.4, 6.4)]);
            } else {
                line(g.p(2.5, 2.5), g.p(13.5, 13.5));
            }
        },
        Icon::Star | Icon::StarFilled => {
            let c = g.p(8.0, 8.4);
            let pts: Vec<Pos2> = (0..10)
                .map(|i| {
                    let r = if i % 2 == 0 { g.s(5.8) } else { g.s(2.5) };
                    let a = -PI / 2.0 + i as f32 * PI / 5.0;
                    c + vec2(a.cos(), a.sin()) * r
                })
                .collect();
            if icon == Icon::StarFilled {
                painter.add(Shape::convex_polygon(
                    pts.iter().step_by(2).cloned().collect(),
                    color,
                    Stroke::NONE,
                ));
                for i in 0..5 {
                    let a = pts[(i * 2 + 9) % 10];
                    let b = pts[i * 2];
                    let d = pts[(i * 2 + 1) % 10];
                    painter.add(Shape::convex_polygon(vec![a, b, d], color, Stroke::NONE));
                }
            }
            painter.add(Shape::closed_line(pts, Stroke::new(w * 0.9, color)));
        },
        Icon::Library => {
            painter.rect_stroke(Rect::from_min_max(g.p(3.0, 3.0), g.p(6.0, 13.0)), 1.0, st, egui::StrokeKind::Middle);
            painter.rect_stroke(Rect::from_min_max(g.p(7.2, 3.0), g.p(10.2, 13.0)), 1.0, st, egui::StrokeKind::Middle);
            line(g.p(11.4, 4.2), g.p(13.4, 12.6));
        },
        Icon::Gear => {
            let c = g.p(8.0, 8.0);
            painter.circle_stroke(c, g.s(2.2), st);
            for i in 0..8 {
                let a = i as f32 * TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                line(c + d * g.s(4.0), c + d * g.s(5.8));
            }
            painter.circle_stroke(c, g.s(4.3), Stroke::new(w * 0.8, color));
        },
        Icon::Search => {
            painter.circle_stroke(g.p(7.0, 7.0), g.s(4.0), st);
            line(g.p(10.0, 10.0), g.p(13.2, 13.2));
        },
        Icon::Globe => {
            let c = g.p(8.0, 8.0);
            painter.circle_stroke(c, g.s(5.6), st);
            line(g.p(2.6, 8.0), g.p(13.4, 8.0));
            let pts: Vec<Pos2> = (0..=24)
                .map(|i| {
                    let t = -PI / 2.0 + PI * i as f32 / 24.0;
                    c + vec2(t.cos() * g.s(2.6), t.sin() * g.s(5.6))
                })
                .collect();
            poly(pts.clone());
            poly(pts.iter().map(|p| pos2(2.0 * c.x - p.x, p.y)).collect());
        },
        Icon::Spaces => {
            for (x, y) in [(3.0, 3.0), (9.0, 3.0), (3.0, 9.0), (9.0, 9.0)] {
                painter.rect_stroke(
                    Rect::from_min_size(g.p(x, y), vec2(g.s(4.0), g.s(4.0))),
                    g.s(1.2),
                    st,
                    egui::StrokeKind::Middle,
                );
            }
        },
        Icon::Mask => {
            let pts = vec![
                g.p(2.0, 6.0),
                g.p(8.0, 5.0),
                g.p(14.0, 6.0),
                g.p(13.0, 10.0),
                g.p(10.5, 11.0),
                g.p(8.0, 9.4),
                g.p(5.5, 11.0),
                g.p(3.0, 10.0),
            ];
            painter.add(Shape::closed_line(pts, st));
            painter.circle_filled(g.p(5.5, 8.0), g.s(1.1), color);
            painter.circle_filled(g.p(10.5, 8.0), g.s(1.1), color);
        },
        Icon::Clock => {
            painter.circle_stroke(g.p(8.0, 8.0), g.s(5.5), st);
            poly(vec![g.p(8.0, 4.8), g.p(8.0, 8.0), g.p(10.4, 9.6)]);
        },
        Icon::Trash => {
            line(g.p(3.0, 4.5), g.p(13.0, 4.5));
            poly(vec![g.p(6.2, 4.5), g.p(6.6, 2.8), g.p(9.4, 2.8), g.p(9.8, 4.5)]);
            poly(vec![g.p(4.3, 4.5), g.p(5.0, 13.2), g.p(11.0, 13.2), g.p(11.7, 4.5)]);
        },
        Icon::Sun => {
            let c = g.p(8.0, 8.0);
            painter.circle_stroke(c, g.s(2.8), st);
            for i in 0..8 {
                let a = i as f32 * TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                line(c + d * g.s(4.6), c + d * g.s(6.0));
            }
        },
        Icon::Moon => {
            let c = g.p(8.0, 8.0);
            let outer = arc(c, g.s(5.4), PI * 0.35, PI * 1.85, 30);
            let inner_c = g.p(10.4, 5.8);
            let mut inner = arc(inner_c, g.s(4.2), PI * 1.62, PI * 0.58, 26);
            let mut pts = outer;
            pts.append(&mut inner);
            painter.add(Shape::closed_line(pts, st));
        },
        Icon::Leaf => {
            let mut pts = arc(g.p(8.0, 13.0), g.s(9.0), -PI * 0.78, -PI * 0.22, 16);
            let mut back = arc(g.p(8.0, -1.0), g.s(9.0), PI * 0.22, PI * 0.78, 16);
            pts.append(&mut back);
            painter.add(Shape::closed_line(pts, st));
            line(g.p(3.4, 12.6), g.p(12.6, 3.4));
        },
        Icon::Dots => {
            for x in [4.0, 8.0, 12.0] {
                painter.circle_filled(g.p(x, 8.0), g.s(1.2), color);
            }
        },
        Icon::Play => {
            painter.add(Shape::closed_line(vec![g.p(5.0, 3.5), g.p(12.5, 8.0), g.p(5.0, 12.5)], st));
        },
        Icon::Check => {
            poly(vec![g.p(3.5, 8.5), g.p(6.6, 11.4), g.p(12.5, 4.8)]);
        },
        Icon::Download => {
            line(g.p(8.0, 2.5), g.p(8.0, 10.0));
            poly(vec![g.p(4.8, 7.0), g.p(8.0, 10.2), g.p(11.2, 7.0)]);
            poly(vec![g.p(3.0, 10.5), g.p(3.0, 13.0), g.p(13.0, 13.0), g.p(13.0, 10.5)]);
        },
        Icon::Folder => {
            poly(vec![g.p(2.5, 12.5), g.p(2.5, 4.0), g.p(6.5, 4.0), g.p(7.8, 5.5), g.p(13.5, 5.5), g.p(13.5, 12.5), g.p(2.5, 12.5)]);
        },
    }
}

/// An indeterminate spinner (used for loading tabs).
pub fn spinner(painter: &Painter, rect: Rect, color: Color32, time: f64) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let start = (time * 5.0) as f32 % TAU;
    let pts = arc(c, r, start, start + PI * 1.3, 24);
    painter.add(Shape::line(pts, Stroke::new((r * 0.35).max(1.4), color)));
}
