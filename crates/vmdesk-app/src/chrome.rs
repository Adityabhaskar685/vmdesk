//! The window frame the app draws itself. GNOME does not decorate Wayland windows, so
//! the title bar (move, maximise on double-click, window menu on right-click), the
//! minimise / maximise / close buttons and the resize edges are ours.

use std::cell::Cell;

use gpui::{
    AnyElement, App, Bounds, CursorStyle, Decorations, HitboxBehavior, MouseButton, Pixels, Point,
    ResizeEdge, Size, Tiling, Window, canvas, div, prelude::*, px, rgb,
};

use crate::icon::{Icon, icon};
use crate::theme::{palette, tint, window_fill};

/// The shadow around the window, which is also where it is resized from.
const SHADOW: Pixels = px(10.);
const ROUNDING: Pixels = px(12.);
const TITLE_HEIGHT: Pixels = px(44.);

/// Which edge or corner of a window `size` large `pos` is on, if any. A tiled side, as every
/// side is when maximized, has none: the content reaches it.
fn resize_edge(pos: Point<Pixels>, size: Size<Pixels>, tiling: Tiling) -> Option<ResizeEdge> {
    let top = !tiling.top && pos.y < SHADOW;
    let bottom = !tiling.bottom && pos.y > size.height - SHADOW;
    let left = !tiling.left && pos.x < SHADOW;
    let right = !tiling.right && pos.x > size.width - SHADOW;
    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, ..) => ResizeEdge::Top,
        (_, true, ..) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

fn cursor_for(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// Whether the app draws the frame (the compositor did not).
fn client_decorated(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// Puts the window's content on its background and, when the app draws the frame, inside
/// rounded corners and a shadow that resizes the window.
pub fn frame(window: &mut Window, content: AnyElement) -> AnyElement {
    let Decorations::Client { tiling } = window.window_decorations() else {
        window.set_client_inset(px(0.));
        return div()
            .size_full()
            .bg(window_fill())
            .child(content)
            .into_any_element();
    };
    window.set_client_inset(SHADOW);
    // Filling the screen it covers other windows, whose text would show through its own.
    let fill = if tiling.is_tiled() || window.is_maximized() {
        rgb(palette().bg)
    } else {
        window_fill()
    };
    let inner = div()
        .size_full()
        .overflow_hidden()
        .cursor(CursorStyle::Arrow)
        .bg(fill)
        .border_color(rgb(palette().border))
        .when(!(tiling.top || tiling.left), |d| d.rounded_tl(ROUNDING))
        .when(!(tiling.top || tiling.right), |d| d.rounded_tr(ROUNDING))
        .when(!(tiling.bottom || tiling.left), |d| d.rounded_bl(ROUNDING))
        .when(!(tiling.bottom || tiling.right), |d| d.rounded_br(ROUNDING))
        .when(!tiling.top, gpui::Styled::border_t_1)
        .when(!tiling.bottom, gpui::Styled::border_b_1)
        .when(!tiling.left, gpui::Styled::border_l_1)
        .when(!tiling.right, gpui::Styled::border_r_1)
        .child(content);
    div()
        .id("window-frame")
        .size_full()
        .relative()
        .when(!tiling.top, |d| d.pt(SHADOW))
        .when(!tiling.bottom, |d| d.pb(SHADOW))
        .when(!tiling.left, |d| d.pl(SHADOW))
        .when(!tiling.right, |d| d.pr(SHADOW))
        .child(
            // Shows the resize cursor over the shadow.
            canvas(
                |_, window, _| {
                    let bounds = Bounds::new(Point::default(), window.viewport_size());
                    window.insert_hitbox(bounds, HitboxBehavior::Normal)
                },
                move |_, hitbox, window, _| {
                    let size = window.viewport_size();
                    if let Some(edge) = resize_edge(window.mouse_position(), size, tiling) {
                        window.set_cursor_style(cursor_for(edge), &hitbox);
                    }
                },
            )
            .size_full()
            .absolute()
            .top_0()
            .left_0(),
        )
        .on_mouse_move({
            // Redraws for the cursor only when the edge under the pointer changes: a redraw
            // on every move would draw every shell again each time.
            let last = Cell::new(resize_edge(
                window.mouse_position(),
                window.viewport_size(),
                tiling,
            ));
            move |e, window, _| {
                let edge = resize_edge(e.position, window.viewport_size(), tiling);
                if last.replace(edge) != edge {
                    window.refresh();
                }
            }
        })
        .on_mouse_down(MouseButton::Left, move |e, window, cx| {
            if let Some(edge) = resize_edge(e.position, window.viewport_size(), tiling) {
                window.start_window_resize(edge);
                cx.stop_propagation();
            }
        })
        .child(inner)
        .into_any_element()
}

/// A round window button, in the style of GNOME's.
fn control(id: &'static str, glyph: Icon, close: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .size(px(24.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(tint(palette().text))
        .cursor_pointer()
        .hover(move |s| {
            s.bg(rgb(if close {
                palette().red
            } else {
                palette().border_strong
            }))
        })
        .child(icon(glyph, px(12.), palette().text))
}

/// The bar across the top of the window, between `leading` and `trailing`. Where the app
/// draws its own frame (GNOME on Wayland), the space between them moves the window and the
/// window buttons follow `trailing`; otherwise the compositor's title bar does both.
pub fn top_bar(window: &Window, leading: AnyElement, trailing: AnyElement) -> AnyElement {
    let decorated = client_decorated(window);
    let maximized = window.is_maximized();
    let drag = div()
        .id("title-drag")
        .flex_1()
        .h_full()
        .when(decorated, |d| {
            d.on_mouse_down(MouseButton::Left, |e, window, _| {
                if e.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_mouse_down(MouseButton::Right, |e, window, _| {
                window.show_window_menu(e.position);
            })
        });
    div()
        .h(TITLE_HEIGHT)
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .child(leading)
        .child(drag)
        .child(trailing)
        .when(decorated, |d| {
            d.child(div().w(px(2.)))
                .child(
                    control("win-minimize", Icon::WinMinimize, false)
                        .on_click(|_, window, _| window.minimize_window()),
                )
                .child(
                    control(
                        "win-maximize",
                        if maximized {
                            Icon::WinRestore
                        } else {
                            Icon::WinMaximize
                        },
                        false,
                    )
                    .on_click(|_, window, _| window.zoom_window()),
                )
                .child(
                    control("win-close", Icon::Close, true)
                        .on_click(|_, _, cx: &mut App| cx.quit()),
                )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    #[test]
    fn edges_and_corners() {
        let s = size(px(800.), px(600.));
        assert_eq!(
            resize_edge(point(px(400.), px(300.)), s, Tiling::default()),
            None
        );
        assert_eq!(
            resize_edge(point(px(2.), px(2.)), s, Tiling::default()),
            Some(ResizeEdge::TopLeft)
        );
        assert_eq!(
            resize_edge(point(px(798.), px(598.)), s, Tiling::default()),
            Some(ResizeEdge::BottomRight)
        );
        assert_eq!(
            resize_edge(point(px(400.), px(1.)), s, Tiling::default()),
            Some(ResizeEdge::Top)
        );
        assert_eq!(
            resize_edge(point(px(799.), px(300.)), s, Tiling::default()),
            Some(ResizeEdge::Right)
        );
    }

    #[test]
    fn a_tiled_side_does_not_resize() {
        let s = size(px(800.), px(600.));
        let tiling = Tiling {
            left: true,
            ..Tiling::default()
        };
        assert_eq!(resize_edge(point(px(2.), px(300.)), s, tiling), None);
        assert_eq!(
            resize_edge(point(px(2.), px(2.)), s, tiling),
            Some(ResizeEdge::Top)
        );
    }
}
