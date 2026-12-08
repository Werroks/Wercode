//! A narrow picture of the whole file beside the editor: each line a row of
//! small bars where its words are, the part on screen lit up. A click goes
//! there; dragging moves the lit part like a scrollbar.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::base::input::RopeExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::EditorState;
use gpui_kit::*;

/// How wide the picture is.
pub const WIDTH: f32 = 84.;
/// How tall one line of the file is in the picture.
const ROW: f32 = 2.;
/// How wide one character is in the picture.
const COLUMN: f32 = 0.75;
/// Characters past this are not drawn.
const MAX_COLUMNS: usize = 100;
const LEFT: f32 = 4.;

/// A drag of the lit part: where the mouse went down, the editor's scroll
/// then, and how far the editor moves for each pixel the mouse moves.
#[derive(Clone, Copy)]
pub struct Drag {
    from: f32,
    scroll: f64,
    ratio: f64,
}

/// Where things are, worked out from the editor's last layout.
struct Geometry {
    /// Lines in the file.
    lines: usize,
    /// The first line drawn at the top of the picture.
    start: usize,
    /// The first and last lines on the editor's screen.
    first: usize,
    last: usize,
    line_height: f64,
    /// The height of the editor's screen.
    view: f64,
    /// The editor's scroll, `<= 0`.
    scroll: f64,
    /// How far the editor can scroll.
    max_scroll: f64,
}

impl Geometry {
    fn of(state: &EditorState, height: Pixels) -> Option<Self> {
        let line_height = f64::from(f32::from(state.line_height()?));
        let view = f64::from(f32::from(state.input_bounds().size.height));
        if line_height <= 0. || view <= 0. {
            return None;
        }
        let map = state.display_map();
        let rows = map.display_row_count().max(1);
        let lines = state.text().lines_len().max(1);
        let scroll = state.scroll_y_f64().min(0.);
        let row_at = |y: f64| ((y / line_height).max(0.) as usize).min(rows - 1);
        let first = map.display_row_to_buffer_line(row_at(-scroll));
        let last = map.display_row_to_buffer_line(row_at(-scroll + view - 1.)).max(first);
        let max_scroll = (state.content_height_f64() - view).max(0.);
        let fit = (f32::from(height) / ROW) as usize;
        let start = if lines <= fit || max_scroll <= 0. {
            0
        } else {
            ((lines - fit) as f64 * (-scroll / max_scroll).clamp(0., 1.)).round() as usize
        };
        Some(Self { lines, start, first, last, line_height, view, scroll, max_scroll })
    }

    /// The lit part, from the top of the picture.
    fn lit(&self) -> (f32, f32) {
        let top = (self.first as f32 - self.start as f32) * ROW;
        (top, (self.last + 1 - self.first) as f32 * ROW)
    }

    /// The line under a point this far from the top of the picture.
    fn line_at(&self, y: f32) -> usize {
        (self.start + (y.max(0.) / ROW) as usize).min(self.lines - 1)
    }

    /// The scroll that puts this line in the middle of the editor's screen.
    fn scroll_for(&self, state: &EditorState, line: usize) -> f64 {
        let row = state.display_map().buffer_line_to_display_row(line) as f64;
        (self.view / 2. - row * self.line_height - self.line_height / 2.).clamp(-self.max_scroll, 0.)
    }

    /// How far the editor scrolls for each pixel the lit part is dragged.
    fn drag_ratio(&self, height: Pixels) -> f64 {
        let track = (self.lines as f32 * ROW).min(f32::from(height));
        let (_, lit) = self.lit();
        if track > lit { self.max_scroll / f64::from(track - lit) } else { 0. }
    }
}

/// The picture of the file in `state`. `marked` are the bookmarked lines;
/// `drag` holds a drag between frames.
pub fn minimap(state: &Entity<EditorState>, marked: Rc<RefCell<Vec<usize>>>, drag: Rc<Cell<Option<Drag>>>) -> impl IntoElement {
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let down = {
        let (state, bounds, drag) = (state.clone(), bounds.clone(), drag.clone());
        move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
            let area = bounds.get();
            let y = f32::from(event.position.y - area.origin.y);
            state.update(cx, |state, cx| {
                let Some(geometry) = Geometry::of(state, area.size.height) else { return };
                let (top, lit) = geometry.lit();
                let mut scroll = geometry.scroll;
                // Outside the lit part, the click first goes to its line.
                if y < top || y > top + lit {
                    scroll = geometry.scroll_for(state, geometry.line_at(y));
                    state.set_scroll_y_f64(scroll, cx);
                }
                drag.set(Some(Drag { from: y, scroll, ratio: geometry.drag_ratio(area.size.height) }));
            });
            cx.stop_propagation();
        }
    };
    let wheel = {
        let state = state.clone();
        move |event: &ScrollEvent, _: &mut Window, cx: &mut App| {
            state.update(cx, |state, cx| {
                let line_height = state.line_height().unwrap_or(px(16.));
                state.scroll_by_y_f64(f64::from(f32::from(event.delta.pixel_delta(line_height).y)), cx);
            });
            cx.stop_propagation();
        }
    };
    let state = state.clone();
    div()
        .id("editor-minimap")
        .flex_none()
        .w(px(WIDTH))
        .h_full()
        .cursor_default()
        .on_mouse_down(MouseButton::Left, down)
        .on_scroll(wheel)
        .child(
            canvas(
                move |area, _, _| bounds.set(area),
                move |area, _, window, cx| paint(&state, &marked, &drag, area, window, cx),
            )
            .size_full(),
        )
}

fn paint(
    state: &Entity<EditorState>,
    marked: &Rc<RefCell<Vec<usize>>>,
    drag: &Rc<Cell<Option<Drag>>>,
    area: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = cx.theme();
    let (text_color, lit_color, mark_color) = (
        theme.foreground.opacity(0.4),
        theme.foreground.opacity(if drag.get().is_some() { 0.14 } else { 0.08 }),
        theme.blue,
    );
    let editor = state.read(cx);
    let Some(geometry) = Geometry::of(editor, area.size.height) else { return };
    let text = editor.text();
    let fit = (f32::from(area.size.height) / ROW) as usize + 1;
    let end = (geometry.start + fit).min(geometry.lines);
    let bar = |line: usize, from: usize, to: usize| {
        Bounds::new(
            point(area.origin.x + px(LEFT + from as f32 * COLUMN), area.origin.y + px((line - geometry.start) as f32 * ROW)),
            size(px((to - from) as f32 * COLUMN), px(ROW * 0.75)),
        )
    };
    let (top, lit) = geometry.lit();
    window.paint_quad(fill(
        Bounds::new(point(area.origin.x, area.origin.y + px(top)), size(area.size.width, px(lit))),
        lit_color,
    ));
    for line in geometry.start..end {
        let mut column = 0;
        let mut word: Option<usize> = None;
        for ch in text.slice_line(line).chars() {
            if ch == '\n' || ch == '\r' || column >= MAX_COLUMNS {
                break;
            }
            if ch.is_whitespace() {
                if let Some(from) = word.take() {
                    window.paint_quad(fill(bar(line, from, column), text_color));
                }
            } else if word.is_none() {
                word = Some(column);
            }
            column += if ch == '\t' { 4 - column % 4 } else { 1 };
        }
        if let Some(from) = word {
            window.paint_quad(fill(bar(line, from, column.min(MAX_COLUMNS)), text_color));
        }
    }
    for &line in marked.borrow().iter().filter(|&&line| line >= geometry.start && line < end) {
        let y = area.origin.y + px((line - geometry.start) as f32 * ROW);
        window.paint_quad(fill(Bounds::new(point(area.origin.x, y - px(1.)), size(px(3.), px(ROW + 2.))), mark_color));
    }

    // The drag goes on wherever the mouse goes, until its button comes up.
    if drag.get().is_some() {
        let (state, drag_move, drag_up) = (state.clone(), drag.clone(), drag.clone());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            let Some(held) = drag_move.get().filter(|_| phase == DispatchPhase::Capture) else { return };
            if event.pressed_button != Some(MouseButton::Left) {
                drag_move.set(None);
                return;
            }
            let moved = f64::from(f32::from(event.position.y - area.origin.y) - held.from);
            state.update(cx, |state, cx| {
                let max_scroll = Geometry::of(state, area.size.height).map_or(0., |geometry| geometry.max_scroll);
                state.set_scroll_y_f64((held.scroll - moved * held.ratio).clamp(-max_scroll, 0.), cx);
            });
        });
        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _| {
            if phase == DispatchPhase::Capture && drag_up.take().is_some() {
                window.refresh();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Geometry;

    fn geometry(lines: usize, first: usize, last: usize, scroll: f64, max_scroll: f64, start: usize) -> Geometry {
        Geometry { lines, start, first, last, line_height: 20., view: 200., scroll, max_scroll }
    }

    #[test]
    fn the_lit_part_and_clicks_follow_the_lines() {
        // A short file: the picture starts at its first line.
        let short = geometry(50, 10, 19, -200., 800., 0);
        assert_eq!(short.lit(), (20., 20.));
        assert_eq!(short.line_at(41.), 20);
        assert_eq!(short.line_at(1000.), 49);
        // Dragging the lit part by one row of the picture moves one line.
        assert_eq!(short.drag_ratio(gpui_kit::px(500.)), 800. / 80.);
        // A long file: the picture starts further down.
        let long = geometry(1000, 500, 509, -10_000., 19_800., 250);
        assert_eq!(long.lit(), (500., 20.));
        assert_eq!(long.line_at(0.), 250);
    }
}
