//! Waveform visualizers drawn with Braille dots and a phosphor afterglow:
//! oscilloscope, vectorscope and a waveform ring around the cover.

use crate::core::art::Rgb;
use crate::core::fft::AnalysisFrame;
use crate::ui::art_widget::lerp_rgb;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::f32::consts::PI;
use std::time::Instant;

/// Dots dimmer than this are not drawn.
const VISIBLE: f32 = 0.1;
/// Level of the static graticule dots.
const GRID: f32 = 0.22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Scope,
    Vector,
    Ring(bool),
}

/// Per-dot brightness that fades over time, like the phosphor of an old CRT.
#[derive(Default)]
pub struct DotGlow {
    key: Option<(Rect, Kind)>,
    w: usize,
    h: usize,
    level: Vec<f32>,
    last: Option<Instant>,
}

impl DotGlow {
    /// Prepare the dot grid for `area` and fade what the previous frames left.
    fn begin(&mut self, area: Rect, kind: Kind, persistence: f32) {
        let now = Instant::now();
        if self.key != Some((area, kind)) {
            self.key = Some((area, kind));
            self.w = usize::from(area.width) * 2;
            self.h = usize::from(area.height) * 4;
            self.level = vec![0.0; self.w * self.h];
        } else {
            let elapsed = self
                .last
                .map_or(0.0, |last| now.duration_since(last).as_secs_f32().min(0.5));
            let fade = (-elapsed / persistence).exp();
            for level in &mut self.level {
                *level *= fade;
            }
        }
        self.last = Some(now);
    }

    fn plot(&mut self, x: i32, y: i32, value: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let level = &mut self.level[y as usize * self.w + x as usize];
        *level = level.max(value);
    }

    fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), value: f32) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as i32;
        for step in 0..=steps {
            let t = step as f32 / steps as f32;
            self.plot(
                (x0 + (x1 - x0) * t).round() as i32,
                (y0 + (y1 - y0) * t).round() as i32,
                value,
            );
        }
    }

    /// Write the lit dots into `buf` as Braille cells; `color(x, y)` gets the
    /// cell center in 0..1 area coordinates.
    fn render(&self, buf: &mut Buffer, area: Rect, color: impl Fn(f32, f32) -> Rgb) {
        const BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
        for row in 0..usize::from(area.height) {
            for col in 0..usize::from(area.width) {
                let mut bits = 0u8;
                let mut bright = 0.0f32;
                for (dx, column) in BITS.iter().enumerate() {
                    for (dy, bit) in column.iter().enumerate() {
                        let level = self.level[(row * 4 + dy) * self.w + col * 2 + dx];
                        if level >= VISIBLE {
                            bits |= bit;
                            bright = bright.max(level);
                        }
                    }
                }
                if bits == 0 {
                    continue;
                }
                let base = color(
                    (col as f32 + 0.5) / f32::from(area.width),
                    (row as f32 + 0.5) / f32::from(area.height),
                );
                let rgb = phosphor(base, bright);
                let position = (area.x + col as u16, area.y + row as u16);
                if let Some(cell) = buf.cell_mut(position) {
                    cell.set_char(char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' '))
                        .set_fg(Color::Rgb(rgb.r, rgb.g, rgb.b));
                }
            }
        }
    }
}

/// Make the accent readable on a dark background, then shade it by `level`:
/// fresh dots run hot (towards white), old ones sink into the background.
fn phosphor(base: Rgb, level: f32) -> Rgb {
    let max = base.r.max(base.g).max(base.b).max(1);
    let lifted = if max < 170 {
        let k = 170.0 / f32::from(max);
        Rgb::new(
            (f32::from(base.r) * k).min(255.0) as u8,
            (f32::from(base.g) * k).min(255.0) as u8,
            (f32::from(base.b) * k).min(255.0) as u8,
        )
    } else {
        base
    };
    if level > 0.85 {
        lerp_rgb(
            lifted,
            Rgb::new(245, 248, 255),
            (level - 0.85) / 0.15 * 0.45,
        )
    } else {
        lerp_rgb(Rgb::new(16, 18, 24), lifted, (level / 0.85).powf(0.7))
    }
}

pub struct Palette {
    pub accent1: Rgb,
    pub accent2: Rgb,
}

impl Palette {
    fn across(&self, t: f32) -> Rgb {
        lerp_rgb(self.accent1, self.accent2, t)
    }
}

/// Oscilloscope across the whole strip, with a dotted center line.
pub fn draw_scope(
    glow: &mut DotGlow,
    buf: &mut Buffer,
    area: Rect,
    analysis: &AnalysisFrame,
    palette: &Palette,
) {
    if area.width < 2 || area.height < 1 {
        return;
    }
    glow.begin(area, Kind::Scope, 0.09);
    let (w, h) = (glow.w as f32, glow.h as f32);
    let mid = (h - 1.0) * 0.5;
    let amp = (h - 1.0) * 0.5;
    for x in (0..glow.w as i32).step_by(6) {
        glow.plot(x, mid.round() as i32, GRID);
    }
    let points = &analysis.scope;
    let last = points.len() - 1;
    let at = |i: usize| (i as f32 * (w - 1.0) / last as f32, mid - points[i] * amp);
    for i in 0..last {
        glow.line(at(i), at(i + 1), 1.0);
    }
    glow.render(buf, area, |x, _| palette.across(x));
}

/// Stereo goniometer: mono plays as a vertical line, wide stereo spreads out.
pub fn draw_vectorscope(
    glow: &mut DotGlow,
    buf: &mut Buffer,
    area: Rect,
    analysis: &AnalysisFrame,
    palette: &Palette,
) {
    if area.width < 2 || area.height < 1 {
        return;
    }
    glow.begin(area, Kind::Vector, 0.16);
    let (w, h) = (glow.w as f32, glow.h as f32);
    let (cx, cy) = ((w - 1.0) * 0.5, (h - 1.0) * 0.5);
    let ry = (h - 1.0) * 0.5;
    // The figure is twice as wide as tall: the strip is far wider than it is high.
    let rx = (ry * 2.0).min((w - 1.0) * 0.5);
    for step in (0..=(ry as i32 * 2)).step_by(4) {
        glow.plot(cx.round() as i32, step, GRID);
    }
    for step in (0..=(rx as i32 * 2)).step_by(6) {
        glow.plot((cx - rx).round() as i32 + step, cy.round() as i32, GRID);
    }
    let at = |(l, r): (f32, f32)| {
        let side = (r - l) * std::f32::consts::FRAC_1_SQRT_2;
        let mid = (l + r) * std::f32::consts::FRAC_1_SQRT_2;
        (cx + side * 0.75 * rx, cy - mid * 0.75 * ry)
    };
    for pair in analysis.xy.windows(2) {
        glow.line(at(pair[0]), at(pair[1]), 1.0);
    }
    glow.render(buf, area, |x, y| {
        let dx = (x - 0.5) * 2.0;
        let dy = (y - 0.5) * 2.0;
        palette.across(dx.hypot(dy).min(1.0))
    });
}

/// A closed waveform loop around the cover: round around the disc, a rounded
/// square around flat covers. Left and right halves mirror each other so the
/// loop has no seam, and the bass gently pushes the whole ring outwards.
pub fn draw_ring(
    glow: &mut DotGlow,
    buf: &mut Buffer,
    area: Rect,
    cover: Rect,
    round: bool,
    analysis: &AnalysisFrame,
    palette: &Palette,
) {
    if area.width < 4 || area.height < 2 || cover.is_empty() {
        return;
    }
    glow.begin(area, Kind::Ring(round), 0.08);
    // Dots are square: a cell is 2 dots wide and 4 tall.
    let cx = f32::from(cover.x.saturating_sub(area.x)) * 2.0 + f32::from(cover.width);
    let cy = f32::from(cover.y.saturating_sub(area.y)) * 4.0 + f32::from(cover.height) * 2.0;
    let half = f32::from(cover.height) * 2.0;
    let stretch = f32::from(cover.width) / half;
    let margin = (f32::from(area.height) * 2.0 - half)
        .min(f32::from(area.width) - f32::from(cover.width))
        .max(2.0);
    let exponent = if round { 2.0 } else { 14.0 };
    // A superellipse scaled by 2^(1/n) just encloses the square cover.
    // The extra dots keep the corners of a flat cover clear of whole Braille cells.
    let base = if round {
        half + 2.5
    } else {
        half * 2f32.powf(1.0 / exponent) + 4.0
    };
    // The loop swings ±amp around `rest`, and the bass adds up to 0.3·amp.
    let amp = ((half + margin - 1.0 - base) / 2.3).max(0.5);
    let rest = base + amp * (1.0 + analysis.bass.clamp(0.0, 1.0) * 0.3);

    let points = &analysis.scope;
    let last = points.len() - 1;
    let steps = ((half + margin) * 2.0 * PI).ceil() as usize;
    let mut prev = None;
    for step in 0..=steps {
        let theta = step as f32 / steps as f32 * 2.0 * PI;
        // 0 at the top, 1 at the bottom, on both sides.
        let along = 1.0 - (theta / PI - 1.0).abs();
        let sample = points[((along * last as f32).round() as usize).min(last)];
        let (sin, cos) = theta.sin_cos();
        let shape = (cos.abs().powf(exponent) + sin.abs().powf(exponent)).powf(-1.0 / exponent);
        let radius = shape * (rest + sample * amp);
        let point = (cx + sin * radius * stretch, cy - cos * radius);
        if let Some(prev) = prev {
            glow.line(prev, point, 1.0);
        }
        prev = Some(point);
    }

    glow.render(buf, area, |x, y| {
        let px = x * f32::from(area.width) * 2.0 - cx;
        let py = y * f32::from(area.height) * 4.0 - cy;
        let angle = px.atan2(-py).abs() / PI;
        palette.across(angle)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(buf: &Buffer) -> Vec<(u16, u16)> {
        buf.content()
            .iter()
            .enumerate()
            .filter(|(_, cell)| {
                cell.symbol()
                    .chars()
                    .next()
                    .is_some_and(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch))
            })
            .map(|(index, _)| buf.pos_of(index))
            .collect()
    }

    fn palette() -> Palette {
        Palette {
            accent1: Rgb::new(40, 120, 200),
            accent2: Rgb::new(200, 80, 160),
        }
    }

    #[test]
    fn scope_draws_a_sine_across_the_strip_and_fades_out() {
        let area = Rect::new(0, 0, 40, 6);
        let mut analysis = AnalysisFrame::default();
        for (i, s) in analysis.scope.iter_mut().enumerate() {
            *s = (i as f32 / 40.0).sin() * 0.9;
        }
        let mut glow = DotGlow::default();
        let mut buf = Buffer::empty(area);
        draw_scope(&mut glow, &mut buf, area, &analysis, &palette());
        let cells = lit(&buf);
        let columns: std::collections::BTreeSet<_> = cells.iter().map(|(x, _)| *x).collect();
        assert_eq!(columns.len(), 40, "the trace spans every column");
        let rows: std::collections::BTreeSet<_> = cells.iter().map(|(_, y)| *y).collect();
        assert!(rows.contains(&0) && rows.contains(&5), "{rows:?}");

        // Old trace decays while the new one is flat.
        analysis.scope.fill(0.0);
        glow.last = Some(Instant::now() - std::time::Duration::from_millis(400));
        let mut buf = Buffer::empty(area);
        draw_scope(&mut glow, &mut buf, area, &analysis, &palette());
        let rows: std::collections::BTreeSet<_> = lit(&buf).iter().map(|(_, y)| *y).collect();
        assert_eq!(rows.len(), 1, "only the centre line is left: {rows:?}");
    }

    #[test]
    fn mono_vectorscope_is_a_vertical_line() {
        let area = Rect::new(0, 0, 60, 8);
        let mut analysis = AnalysisFrame::default();
        for (i, p) in analysis.xy.iter_mut().enumerate() {
            let s = (i as f32 / 9.0).sin() * 0.9;
            *p = (s, s);
        }
        let mut glow = DotGlow::default();
        let mut buf = Buffer::empty(area);
        draw_vectorscope(&mut glow, &mut buf, area, &analysis, &palette());
        let cells = lit(&buf);
        let trace: Vec<_> = cells
            .iter()
            .filter(|(x, y)| *y != 3 && *y != 4 || (*x == 29 || *x == 30))
            .collect();
        assert!(
            trace.iter().all(|(x, _)| (29..=30).contains(x)),
            "{trace:?}"
        );
        assert!(trace.iter().any(|(_, y)| *y == 0) && trace.iter().any(|(_, y)| *y == 7));
    }

    #[test]
    fn ring_stays_outside_the_cover_and_inside_the_area() {
        for round in [true, false] {
            let area = Rect::new(2, 1, 64, 32);
            let cover = Rect::new(12, 6, 44, 22);
            let mut analysis = AnalysisFrame::default();
            for (i, s) in analysis.scope.iter_mut().enumerate() {
                *s = if i % 2 == 0 { 1.0 } else { -1.0 };
            }
            analysis.bass = 1.0;
            let mut glow = DotGlow::default();
            let mut buf = Buffer::empty(Rect::new(0, 0, 70, 36));
            draw_ring(
                &mut glow,
                &mut buf,
                area,
                cover,
                round,
                &analysis,
                &palette(),
            );
            let cells = lit(&buf);
            assert!(cells.len() > 60, "{}", cells.len());
            for (x, y) in cells {
                assert!(area.contains((x, y).into()), "({x}, {y}) left the area");
                if round {
                    // The disc is the circle inscribed in the cover.
                    let dx = (f32::from(x) + 0.5 - 34.0) * 2.0;
                    let dy = (f32::from(y) + 0.5 - 17.0) * 4.0;
                    assert!(dx.hypot(dy) > 44.0, "({x}, {y}) is on the disc");
                } else {
                    assert!(!cover.contains((x, y).into()), "({x}, {y}) is on the cover");
                }
            }
        }
    }
}
