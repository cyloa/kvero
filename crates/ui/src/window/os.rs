//! What the window asks of the system it runs on through winit's per-system extensions: on
//! Windows the colours of the frame it draws and the program's icon, on Wayland the
//! application id. Each call takes winit's types, so this stays beside the window instead of in
//! the platform crate, which does not depend on winit.

use winit::window::{Window, WindowAttributes};

use super::{Frame, WindowOptions};

/// `attrs` with what the system takes when the window is created: on Windows the colours of
/// `frame`, so the window's first frame has them already, and the program's icon; on Wayland
/// the application id, by which the compositor finds the desktop entry and its icon.
pub(super) fn creation(attrs: WindowAttributes, opts: &WindowOptions, frame: Option<Frame>) -> WindowAttributes {
    #[cfg(windows)]
    let attrs = {
        use winit::dpi::PhysicalSize;
        use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
        use winit::window::Icon;
        let mut attrs = attrs;
        if let Some(c) = frame.map(Colors::of) {
            attrs =
                attrs.with_theme(Some(c.theme)).with_title_background_color(Some(c.title_bar)).with_title_text_color(c.title).with_border_color(Some(c.border));
        }
        // The program's own icon: Windows' small size for the title bar, a large one for the
        // taskbar, which picks the size it shows from it. A program without the resource
        // keeps Windows' default icon.
        if let Some(id) = opts.icon_resource {
            attrs =
                attrs.with_window_icon(Icon::from_resource(id, None).ok()).with_taskbar_icon(Icon::from_resource(id, Some(PhysicalSize::new(256, 256))).ok());
        }
        attrs
    };
    // The feature is on by default; winit has Wayland only on the free Unixes.
    #[cfg(all(feature = "wayland", unix, not(any(target_vendor = "apple", target_os = "android"))))]
    let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, opts.app_id.clone(), opts.app_id.clone());
    // Not every system takes either.
    let _ = (opts, frame);
    attrs
}

/// Gives an open window the colours of `frame`. Only Windows draws the frame; on Wayland and
/// X11 the compositor's decorations (or none) stay as they are.
pub(super) fn apply_frame(window: &Window, frame: Frame) {
    #[cfg(windows)]
    {
        use winit::platform::windows::WindowExtWindows;
        let c = Colors::of(frame);
        window.set_theme(Some(c.theme));
        window.set_title_background_color(Some(c.title_bar));
        window.set_title_text_color(c.title);
        window.set_border_color(Some(c.border));
    }
    #[cfg(not(windows))]
    let _ = (window, frame);
}

/// A [`Frame`] as Windows takes it: light or dark, which also colours the caption buttons, and
/// the colours from `0x00RRGGBB`.
#[cfg(windows)]
struct Colors {
    theme: winit::window::Theme,
    title_bar: winit::platform::windows::Color,
    title: winit::platform::windows::Color,
    border: winit::platform::windows::Color,
}

#[cfg(windows)]
impl Colors {
    fn of(frame: Frame) -> Colors {
        use winit::platform::windows::Color;
        let color = |rgb: u32| Color::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
        let theme = if frame.light { winit::window::Theme::Light } else { winit::window::Theme::Dark };
        Colors { theme, title_bar: color(frame.title_bar), title: color(frame.title), border: color(frame.border) }
    }
}
