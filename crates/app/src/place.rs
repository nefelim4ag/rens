//! The place of the main window. Rens keeps it for the next start.

use gpui_kit::*;
use rens_core::state::WindowPlace;

/// `None` when the system does not tell the place, for example while the display goes away.
pub fn now(window: &Window, cx: &App) -> Option<WindowPlace> {
    let display = window.display(cx);
    if cfg!(target_os = "macos") && display.is_none() {
        return None;
    }
    let kind = window.window_bounds();
    let Bounds { origin, size } = kind.get_bounds();
    Some(WindowPlace {
        display: display.and_then(|d| d.uuid().ok()).map(|id| id.to_string()).unwrap_or_default(),
        x: origin.x.as_f32(),
        y: origin.y.as_f32(),
        width: size.width.as_f32(),
        height: size.height.as_f32(),
        is_maximized: matches!(kind, WindowBounds::Maximized(_)),
        is_fullscreen: matches!(kind, WindowBounds::Fullscreen(_)),
    })
}

/// Where the window opens. Without its display, or out of reach there, it opens in the center.
pub fn again(place: &WindowPlace, cx: &App) -> (Option<DisplayId>, WindowBounds) {
    let bounds = Bounds::new(point(px(place.x), px(place.y)), size(px(place.width.max(400.)), px(place.height.max(300.))));
    let display = cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|id| id.to_string() == place.display));
    let display = display.filter(|d| is_reachable(bounds, d.visible_bounds())).map(|d| d.id());
    let bounds = if display.is_some() {
        bounds
    } else {
        let room = cx.primary_display().map_or(bounds.size, |d| d.visible_bounds().size);
        Bounds::centered(None, bounds.size.min(&room), cx)
    };
    let kind = if place.is_fullscreen {
        WindowBounds::Fullscreen(bounds)
    } else if place.is_maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    (display, kind)
}

/// The user can see and drag the top bar.
fn is_reachable(window: Bounds<Pixels>, screen: Bounds<Pixels>) -> bool {
    let bar = Bounds::new(window.origin, size(window.size.width, px(40.)));
    let seen = bar.intersect(&screen).size;
    seen.width >= px(200.) && seen.height >= px(20.)
}

#[cfg(test)]
mod tests {
    // `#[test]` of a glob import of the library calls itself without an end.
    use gpui_kit::{Bounds, Size, TestAppContext, WindowBounds, point, px, size};
    use rens_core::state::WindowPlace;
    use super::again;

    #[gpui_kit::test]
    fn the_window_opens_where_it_was(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let display = cx.primary_display().unwrap();
            let Size { width, height } = display.visible_bounds().size;
            let mut place = WindowPlace { display: display.uuid().unwrap().to_string(), x: 30., y: 40., width: 700., height: 500., ..Default::default() };
            let bounds = Bounds::new(point(px(30.), px(40.)), size(px(700.), px(500.)));
            assert_eq!(again(&place, cx), (Some(display.id()), WindowBounds::Windowed(bounds)));
            place.is_maximized = true;
            assert_eq!(again(&place, cx).1, WindowBounds::Maximized(bounds));
            let center = WindowBounds::Maximized(Bounds::centered(None, size(px(700.), px(500.)), cx));
            for (x, y) in [(width.as_f32(), 40.), (30., height.as_f32()), (-600., 40.), (30., -100.)] {
                assert_eq!(again(&WindowPlace { x, y, ..place.clone() }, cx), (None, center), "{x} {y}");
            }
            // This display is not there now, and the window was larger than the one that is.
            let other = WindowPlace { display: "other".into(), width: 9000., height: 9000., ..place };
            assert_eq!(again(&other, cx).1.get_bounds().size, display.visible_bounds().size);
        });
    }
}
